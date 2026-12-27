// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::recognize::is_control;
use super::*;
use crate::shader::ir::{builtin_id, CmpOp, CompiledShader, Op, VecBinOp, VecUnOp};

/// Where one IR register's value lives inside the tape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RVal {
    /// A temporary produced by the op that wrote this IR register.
    Temp(u16),
    Input(u16),
    Uniform(u16),
    /// Slot in the compact constant window.
    Const(u16),
    /// An operand the op does not read.
    Unused,
}

/// One recognized IR op before temporaries are assigned. Each operand keeps one source per
/// lane, so a multi-lane read may span different producers (e.g. `normalize(vec3(x, y, 1.0))`).
#[derive(Clone, Copy, Debug)]
pub(super) struct RawOp {
    pub(super) kind: u8,
    pub(super) width: u8,
    pub(super) dst: u16,
    pub(super) lanes: u8,
    pub(super) a: [RVal; 4],
    pub(super) b: [RVal; 4],
    pub(super) c: [RVal; 4],
    /// Accumulator lanes for `K_SAMPLE2D_MADD`, unused otherwise.
    pub(super) d: [RVal; 4],
    /// Scalar UV offset sources for shifted sample ops, unused otherwise.
    pub(super) du: RVal,
    pub(super) dv: RVal,
    /// Sampler unit for sample ops or flags for fused ops.
    pub(super) imm: u8,
}

/// Raw-op kinds encoded as `K_EXT` micro-ops with a discriminator in `c`.
const R_REFLECT3: u8 = 0x40;
const R_SINCOS: u8 = 0x41;
const R_SAMPLE2D_LOD: u8 = 0x42;
const R_SAMPLE_CUBE: u8 = 0x43;
const R_SAMPLE_CUBE_LOD: u8 = 0x44;
const R_SAMPLE2D_SHADOW: u8 = 0x45;

/// Pre-fusion raw-op budget: fusions shrink the stream before the tape cap is checked.
const MAX_RAW_TAPE_OPS: usize = MAX_TAPE_OPS * 2;
/// Highest uniform index a `K_LOAD` op can address: six bits in `a` plus eight in `c`.
const KLOAD_UNIFORM_LIMIT: usize = 1 << 14;

impl RawOp {
    #[inline(always)]
    pub(super) fn kind(&self) -> u8 {
        self.kind
    }

    #[inline(always)]
    pub(super) fn dst(&self) -> u16 {
        self.dst
    }

    #[inline(always)]
    pub(super) fn a(&self) -> [RVal; 4] {
        self.a
    }

    #[inline(always)]
    pub(super) fn b(&self) -> [RVal; 4] {
        self.b
    }

    #[inline(always)]
    pub(super) fn c(&self) -> [RVal; 4] {
        self.c
    }
}

/// Marks an operand the op does not read.
const NO_REG: u16 = u16::MAX;

fn src_of(regs: &[Option<RVal>], reg: u16) -> Option<RVal> {
    regs.get(reg as usize).copied().flatten()
}

/// Appends one micro-op, first binding its destination run to fresh temporaries.
#[allow(clippy::too_many_arguments)]
fn emit_op(
    raw: &mut Vec<RawOp>,
    regs: &mut [Option<RVal>],
    kind: u8,
    width: u8,
    dst: u16,
    lanes: u8,
    a: u16,
    b: u16,
    c: u16,
) -> Option<()> {
    let ol = operand_lanes(kind, width);
    let take = |r: u16, n: u8| -> Option<[RVal; 4]> {
        let mut out = [RVal::Unused; 4];
        if r == NO_REG {
            return Some(out);
        }
        for (k, slot) in out.iter_mut().enumerate().take(n as usize) {
            *slot = src_of(regs, r + k as u16)?;
        }
        Some(out)
    };
    let (av, bv, cv) = (take(a, ol[0])?, take(b, ol[1])?, take(c, ol[2])?);
    if raw.len() >= MAX_RAW_TAPE_OPS {
        return None;
    }
    for k in 0..lanes as u16 {
        *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Temp(dst + k));
    }
    raw.push(RawOp {
        kind,
        width,
        dst,
        lanes,
        a: av,
        b: bv,
        c: cv,
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    });
    Some(())
}

/// Number of consecutive operand lanes each operand of `kind` reads.
fn operand_lanes(kind: u8, width: u8) -> [u8; 4] {
    match kind {
        K_DOT3 => [3, 3, 0, 0],
        K_NORM3 => [3, 0, 0, 0],
        K_VADD | K_VSUB | K_VMUL | K_DIV | K_MAX | K_MIN => [width, width, 0, 0],
        K_VMULS => [width, 1, 0, 0],
        K_VFMADD => [width, width, width, 0],
        K_VFMADDS | K_VFMSUB_S => [width, 1, width, 0],
        K_VSELECT => [1, width, width, 0],
        K_SMOOTHSTEP | K_SMOOTHSTEP_PRE => [width, width, width, 0],
        K_VMIXS => [width, width, 1, 0],
        K_VCLAMPS => [width, 1, 1, 0],
        K_LOAD => [width, 0, 0, 0],
        K_SAMPLE2D | K_CMP | K_AND | K_DISCARD_CMP => [1, 1, 0, 0],
        K_SAMPLE2D_MULS => [1, 1, 1, 0],
        K_SAMPLE2D_MADD => [1, 1, 1, width],
        K_NORM3_BIN => [3, 3, 0, 0],
        K_DOT3_MAX => [3, 3, 1, 0],
        K_EXT => [width, 1, 0, 0],
        R_REFLECT3 => [3, 3, 0, 0],
        R_SINCOS => [1, 0, 0, 0],
        R_SAMPLE2D_LOD | R_SAMPLE_CUBE | R_SAMPLE2D_SHADOW => [3, 0, 0, 0],
        R_SAMPLE_CUBE_LOD => [4, 0, 0, 0],
        K_VMUL_ADD | K_VMUL_SUB | K_VMUL_MUL | K_VMUL_SUBR => [width, 1, 1, 0],
        K_SUB_DIV_CLAMP => [1, 1, 1, 0],
        K_LEN2 => [1, 1, 0, 0],
        K_DISCARD_IF => [1, 0, 0, 0],
        _ => [1, 1, 1, 0],
    }
}

/// Collects the temporaries one op reads, for the last-use pass.
fn raw_reads(op: &RawOp, out: &mut [u16; 16]) -> usize {
    let mut n = 0;
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, lanes) in [
        (&op.a(), ol[0]),
        (&op.b(), ol[1]),
        (&op.c(), ol[2]),
        (&op.d, ol[3]),
    ] {
        for &v in &vals[..lanes as usize] {
            if let RVal::Temp(r) = v {
                if n < out.len() {
                    out[n] = r;
                    n += 1;
                }
            }
        }
    }
    for v in [op.du, op.dv] {
        if let RVal::Temp(r) = v {
            if n < out.len() {
                out[n] = r;
                n += 1;
            }
        }
    }
    n
}

/// Encodes one operand, widening the varying and uniform coverage the caller must satisfy.
fn enc_src(v: RVal, lanes: u8, map: &[u8], inputs: &mut u8, uniforms: &mut u16) -> Option<u8> {
    match v {
        RVal::Temp(r) => {
            let p = *map.get(r as usize)?;
            if p == u8::MAX || usize::from(p) + usize::from(lanes) > MAX_TEMPS {
                return None;
            }
            Some((SRC_TEMP << 6) | p)
        }
        RVal::Input(slot) => {
            let top = slot.checked_add(u16::from(lanes) - 1)?;
            if top >= 64 {
                return None;
            }
            *inputs = (*inputs).max((top + 1) as u8);
            Some((SRC_INPUT << 6) | slot as u8)
        }
        RVal::Uniform(idx) => {
            let top = idx.checked_add(u16::from(lanes) - 1)?;
            if top >= 64 {
                return None;
            }
            *uniforms = (*uniforms).max(top + 1);
            Some((SRC_UNIFORM << 6) | idx as u8)
        }
        RVal::Const(slot) => {
            let top = usize::from(slot) + usize::from(lanes);
            (top <= MAX_TAPE_CONSTS).then_some((SRC_CONST << 6) | slot as u8)
        }
        RVal::Unused => Some(0),
    }
}

/// True when every lane of a multi-lane operand already sits in one addressable run.
fn run_is_contiguous(vals: &[RVal; 4], lanes: u8, map: &[u8]) -> Option<u8> {
    let lanes = lanes as usize;
    match vals[0] {
        RVal::Temp(base) => {
            let p = *map.get(base as usize)?;
            if p == u8::MAX || usize::from(p) + lanes > MAX_TEMPS {
                return None;
            }
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                let RVal::Temp(r) = v else { return None };
                if r != base + k as u16 || map.get(r as usize).copied() != Some(p + k as u8) {
                    return None;
                }
            }
            Some((SRC_TEMP << 6) | p)
        }
        RVal::Input(slot) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Input(slot + k as u16) {
                    return None;
                }
            }
            (slot as usize + lanes <= 64).then_some((SRC_INPUT << 6) | slot as u8)
        }
        RVal::Uniform(idx) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Uniform(idx + k as u16) {
                    return None;
                }
            }
            (idx as usize + lanes <= 64).then_some((SRC_UNIFORM << 6) | idx as u8)
        }
        RVal::Const(slot) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Const(slot + k as u16) {
                    return None;
                }
            }
            (usize::from(slot) + lanes <= MAX_TAPE_CONSTS).then_some((SRC_CONST << 6) | slot as u8)
        }
        RVal::Unused => None,
    }
}

/// Bitmasks of the few non-temp sources a tape hoists into temp slots at its start.
struct Hoist {
    input: u64,
    uniform: u64,
    constant: u64,
    uniform_base: u8,
    constant_base: u8,
}

impl Hoist {
    const NONE: Self = Self {
        input: 0,
        uniform: 0,
        constant: 0,
        uniform_base: 0,
        constant_base: 0,
    };

    fn new(input: u64, uniform: u64, constant: u64) -> Self {
        let uniform_base = input.count_ones() as u8;
        let constant_base = uniform_base + uniform.count_ones() as u8;
        Self {
            input,
            uniform,
            constant,
            uniform_base,
            constant_base,
        }
    }

    fn slot(&self, v: RVal) -> Option<u8> {
        let (mask, idx, base) = match v {
            RVal::Input(s) if (s as usize) < 64 => (self.input, u32::from(s), 0),
            RVal::Uniform(i) if (i as usize) < 64 => {
                (self.uniform, u32::from(i), self.uniform_base)
            }
            RVal::Const(c) if (c as usize) < MAX_TAPE_CONSTS => {
                (self.constant, u32::from(c), self.constant_base)
            }
            _ => return None,
        };
        if mask & (1u64 << idx) == 0 {
            return None;
        }
        let below = mask & ((1u64 << idx) - 1);
        Some(base + below.count_ones() as u8)
    }

    fn encode(&self, vals: &[RVal; 4], lanes: u8) -> Option<u8> {
        let base = self.slot(vals[0])?;
        for (k, &v) in vals.iter().enumerate().take(lanes as usize).skip(1) {
            let want = match vals[0] {
                RVal::Input(s) => RVal::Input(s + k as u16),
                RVal::Uniform(i) => RVal::Uniform(i + k as u16),
                RVal::Const(c) => RVal::Const(c + k as u16),
                _ => return None,
            };
            if v != want || self.slot(want)? != base + k as u8 {
                return None;
            }
        }
        Some((SRC_TEMP << 6) | base)
    }
}

fn mark_source(v: RVal, input: &mut u64, uniform: &mut u64, constant: &mut u64) {
    match v {
        RVal::Input(s) if (s as usize) < 64 => *input |= 1u64 << s,
        RVal::Uniform(i) if (i as usize) < 64 => *uniform |= 1u64 << i,
        RVal::Const(c) if (c as usize) < MAX_TAPE_CONSTS => *constant |= 1u64 << c,
        _ => {}
    }
}

/// Scans raw ops for the source bitmasks and whether hoisting is worth its load ops.
#[inline(never)]
fn source_masks(raw: &[RawOp]) -> (u64, u64, u64, bool) {
    let (mut input, mut uniform, mut constant) = (0u64, 0u64, 0u64);
    let (mut any_uv, mut any_other) = (false, false);
    let mut reads = 0u32;
    for op in raw {
        let ol = operand_lanes(op.kind(), op.width);
        for (vals, lanes) in [
            (&op.a(), ol[0]),
            (&op.b(), ol[1]),
            (&op.c(), ol[2]),
            (&op.d, ol[3]),
        ] {
            for &v in &vals[..lanes as usize] {
                mark_source(v, &mut input, &mut uniform, &mut constant);
                if matches!(v, RVal::Input(_) | RVal::Uniform(_) | RVal::Const(_)) {
                    reads += 1;
                }
            }
        }
        for v in [op.du, op.dv] {
            mark_source(v, &mut input, &mut uniform, &mut constant);
            if matches!(v, RVal::Input(_) | RVal::Uniform(_) | RVal::Const(_)) {
                reads += 1;
            }
        }
        if matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) {
            if op.imm & UV_PATH_BIT != 0 {
                any_uv = true;
            }
        } else {
            any_other = true;
        }
    }
    // Sample-only tapes read uniforms and constants as cheap broadcasts, so hoisting them
    // into full temp registers costs more than it saves and disables the input UV fast path.
    // A tape that reads each source once pays a copy for every hoisted run and gains nothing.
    let distinct = input.count_ones() + uniform.count_ones() + constant.count_ones();
    let skip_hoist = (any_uv && !any_other) || reads <= distinct;
    (input, uniform, constant, skip_hoist)
}

/// Appends one micro-op to the tape being built.
#[inline(always)]
fn push_op(tape: &mut MicroTape, op_len: &mut usize, op: MicroOp) -> Option<()> {
    if *op_len >= MAX_TAPE_OPS {
        return None;
    }
    tape.ops[*op_len] = op;
    *op_len += 1;
    Some(())
}

/// Encodes one scalar operand, using its hoisted temp slot when present.
fn enc_scalar(
    v: RVal,
    map: &[u8],
    hoist: &Hoist,
    inputs: &mut u8,
    uniforms: &mut u16,
) -> Option<u8> {
    if let Some(slot) = hoist.slot(v) {
        return Some((SRC_TEMP << 6) | slot);
    }
    enc_src(v, 1, map, inputs, uniforms)
}

/// Encodes a multi-lane operand, gathering lanes from different producers into one temp run.
#[allow(clippy::too_many_arguments)]
fn enc_run(
    vals: &[RVal; 4],
    lanes: u8,
    map: &[u8],
    hoist: &Hoist,
    inputs: &mut u8,
    uniforms: &mut u16,
    used: &mut u32,
    gather: &mut u32,
    tape: &mut MicroTape,
    op_len: &mut usize,
) -> Option<u8> {
    if lanes == 0 {
        return Some(0);
    }
    if let Some(encoded) = hoist.encode(vals, lanes) {
        return Some(encoded);
    }
    if lanes == 1 {
        return enc_scalar(vals[0], map, hoist, inputs, uniforms);
    }
    if let Some(encoded) = run_is_contiguous(vals, lanes, map) {
        let top = match vals[0] {
            RVal::Input(slot) | RVal::Uniform(slot) => slot + u16::from(lanes) - 1,
            _ => 0,
        };
        match vals[0] {
            RVal::Input(_) => {
                if top >= 64 {
                    return None;
                }
                *inputs = (*inputs).max((top + 1) as u8);
            }
            RVal::Uniform(_) => {
                if top >= 64 {
                    return None;
                }
                *uniforms = (*uniforms).max(top + 1);
            }
            _ => {}
        }
        return Some(encoded);
    }
    let dst = alloc_run(*used, lanes)?;
    let mask = run_mask(dst, lanes);
    *used |= mask;
    *gather |= mask;
    for (k, &v) in vals.iter().enumerate().take(lanes as usize) {
        let src = enc_scalar(v, map, hoist, inputs, uniforms)?;
        push_op(tape, op_len, MicroOp::new(K_MOV, dst + k as u8, src, 0, 0))?;
    }
    Some((SRC_TEMP << 6) | dst)
}

/// True when two half-open register runs share no register.
fn runs_disjoint(a: u16, an: u16, b: u16, bn: u16) -> bool {
    a + an <= b || b + bn <= a
}

/// True when a raw op after `start` or a tape output reads `reg` before redefining it.
fn reg_live_after(raw: &[RawOp], out_vals: &[RVal; 4], start: usize, reg: u16) -> bool {
    let mut reads = [0u16; 16];
    for op in &raw[start..] {
        let n = raw_reads(op, &mut reads);
        if reads[..n].contains(&reg) {
            return true;
        }
        if op_writes(op, reg) {
            return false;
        }
    }
    out_vals
        .iter()
        .any(|v| matches!(v, RVal::Temp(r) if *r == reg))
}

/// Fuses `Sample2D` plus a scalar weight mul/madd when the sample run dies at the consumer.
fn fuse_sample2d(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let sample = raw[i];
        let consumer = raw[i + 1];
        let madd = consumer.kind() == K_VFMADDS;
        let muls = consumer.kind() == K_VMULS;
        if sample.kind() != K_SAMPLE2D
            || sample.width != 4
            || sample.lanes != 4
            || sample.imm >= 8
            || !(madd || muls)
        {
            i += 1;
            continue;
        }
        let width = consumer.width;
        if width == 0 || width > 4 || consumer.lanes != width {
            i += 1;
            continue;
        }
        let wn = u16::from(width);
        let sbase = sample.dst();
        let dst = consumer.dst();
        let sample_lanes = (0..wn).all(|k| consumer.a()[k as usize] == RVal::Temp(sbase + k));
        let dst_clear = runs_disjoint(dst, wn, sbase, 4);
        let weight_clear = !matches!(consumer.b()[0], RVal::Temp(r) if sbase <= r && r < sbase + 4);
        let sample_clear = (sbase..sbase + 4).all(|r| !reg_live_after(raw, out_vals, i + 2, r));
        let mut acc_ok = true;
        let mut acc_base = 0u16;
        if madd {
            match consumer.c()[0] {
                RVal::Temp(r) => acc_base = r,
                _ => acc_ok = false,
            }
            if acc_ok {
                acc_ok = (0..wn).all(|k| consumer.c()[k as usize] == RVal::Temp(acc_base + k));
            }
            if acc_ok {
                let same = acc_base == dst;
                let disjoint =
                    runs_disjoint(acc_base, wn, dst, wn) && runs_disjoint(acc_base, wn, sbase, 4);
                let acc_clear =
                    (acc_base..acc_base + wn).all(|r| !reg_live_after(raw, out_vals, i + 2, r));
                acc_ok = (same || disjoint) && acc_clear;
            }
        }
        if !(sample_lanes && dst_clear && weight_clear && sample_clear && acc_ok) {
            i += 1;
            continue;
        }
        let fused = RawOp {
            kind: if madd {
                K_SAMPLE2D_MADD
            } else {
                K_SAMPLE2D_MULS
            },
            width,
            dst,
            lanes: consumer.lanes,
            a: sample.a(),
            b: sample.b(),
            c: consumer.b(),
            d: if madd {
                consumer.c()
            } else {
                [RVal::Unused; 4]
            },
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: sample.imm,
        };
        raw[i] = fused;
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses `VADD`/`VSUB` + `Norm3` and `Dot3` + `Max` when the intermediate run dies.
fn fuse_lit_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        if matches!(first.kind(), K_VADD | K_VSUB)
            && first.width == 3
            && first.lanes == 3
            && second.kind() == K_NORM3
            && second.width == 3
            && second.lanes == 3
        {
            let lanes_ok = (0..3).all(|k| second.a()[k] == RVal::Temp(first.dst() + k as u16));
            let dead = (0..3).all(|r| !reg_live_after(raw, out_vals, i + 2, first.dst() + r));
            if lanes_ok && dead {
                raw[i] = RawOp {
                    kind: K_NORM3_BIN,
                    width: 3,
                    dst: second.dst(),
                    lanes: 3,
                    a: first.a(),
                    b: first.b(),
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: u8::from(first.kind() == K_VSUB),
                };
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        if first.kind() == K_DOT3
            && first.width == 3
            && first.lanes == 1
            && second.kind() == K_MAX
            && second.width == 1
            && second.lanes == 1
            && second.a()[0] == RVal::Temp(first.dst())
            && !matches!(second.b()[0], RVal::Temp(r) if r == first.dst())
            && !reg_live_after(raw, out_vals, i + 2, first.dst())
        {
            raw[i] = RawOp {
                kind: K_DOT3_MAX,
                width: 3,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: second.b(),
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            };
            raw.remove(i + 1);
            i += 1;
            continue;
        }
        i += 1;
    }
}

/// True when `vals[..lanes]` is the contiguous temporary run starting at `base`.
fn temp_run(vals: &[RVal; 4], lanes: u8, base: u16) -> bool {
    (0..lanes as usize).all(|k| vals[k] == RVal::Temp(base + k as u16))
}

/// Fuses `max(x, lo)` followed by `min(.., hi)` on the same lane run into one clamp when the
/// intermediate run dies.
pub(super) fn fuse_clamp_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        let width = first.width;
        let ok = first.kind() == K_EXT
            && first.imm == EXT_VMAXS
            && width != 0
            && width <= 4
            && first.lanes == width
            && second.kind() == K_EXT
            && second.imm == EXT_VMINS
            && second.width == width
            && second.lanes == width
            && temp_run(&second.a(), width, first.dst())
            && runs_disjoint(
                first.dst(),
                u16::from(width),
                second.dst(),
                u16::from(width),
            )
            && !matches!(
                second.b()[0],
                RVal::Temp(r) if r >= first.dst() && r < first.dst() + u16::from(width)
            )
            && !run_live_after(raw, out_vals, i + 2, first.dst(), width);
        if !ok {
            i += 1;
            continue;
        }
        raw[i] = RawOp {
            kind: K_VCLAMPS,
            width,
            dst: second.dst(),
            lanes: width,
            a: first.a(),
            b: first.b(),
            c: second.b(),
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        };
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses a scalar `sin`/`cos` into the `mul` or `mul_add` that feeds it when the intermediate
/// dies, so the trigonometric op reads the product straight from registers.
fn fuse_sin_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        let scalar = first.width == 1 && first.lanes == 1;
        let feeds = second.kind() == K_EXT
            && second.width == 1
            && second.lanes == 1
            && second.a()[0] == RVal::Temp(first.dst())
            && (first.dst() == second.dst() || !reg_live_after(raw, out_vals, i + 2, first.dst()));
        let trig = matches!(second.imm, EXT_SIN | EXT_COS);
        if !(scalar && feeds && trig) {
            i += 1;
            continue;
        }
        let fused = if first.kind() == K_MUL {
            RawOp {
                kind: K_EXT,
                width: 1,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: [RVal::Unused; 4],
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: if second.imm == EXT_SIN {
                    EXT_MUL_SIN
                } else {
                    EXT_MUL_COS
                },
            }
        } else if first.kind() == K_MULADD && second.imm == EXT_SIN {
            RawOp {
                kind: K_MULADD_SIN,
                width: 1,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: first.c(),
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            }
        } else {
            i += 1;
            continue;
        };
        raw[i] = fused;
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses `(a * s) -/+ c`, `(a * s1) * s2`, `sqrt(y*y + x*x)` and `clamp((a - b) / c, 0, 1)`
/// when the intermediate results die at the last consumer.
fn fuse_chain_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4], consts: &[f32; MAX_TAPE_CONSTS]) {
    let mut i = 0;
    while i < raw.len() {
        if i + 2 < raw.len() {
            let first = raw[i];
            let second = raw[i + 1];
            let third = raw[i + 2];
            if let Some(fused) = fuse_len2(first, second, third, raw, out_vals, i)
                .or_else(|| fuse_sub_div_clamp(first, second, third, raw, out_vals, i, consts))
            {
                raw[i] = fused;
                raw.remove(i + 1);
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        if i + 1 < raw.len() {
            let first = raw[i];
            let second = raw[i + 1];
            if let Some(fused) = fuse_vmul_pair(first, second, raw, out_vals, i) {
                raw[i] = fused;
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        i += 1;
    }
}

/// Fuses `sqrt(square(y) + square(x))` from a multiply, multiply-add and square root.
fn fuse_len2(
    first: RawOp,
    second: RawOp,
    third: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
) -> Option<RawOp> {
    if first.kind() != K_MUL
        || first.width != 1
        || first.lanes != 1
        || second.kind() != K_MULADD
        || second.width != 1
        || second.lanes != 1
        || third.kind() != K_SQRT
        || third.width != 1
        || third.lanes != 1
    {
        return None;
    }
    if first.a()[0] != first.b()[0]
        || second.a()[0] != second.b()[0]
        || second.c()[0] != RVal::Temp(first.dst())
        || third.a()[0] != RVal::Temp(second.dst())
    {
        return None;
    }
    let (x, y) = (first.a()[0], second.a()[0]);
    for v in [x, y] {
        if let RVal::Temp(r) = v {
            if r == first.dst() || r == second.dst() {
                return None;
            }
        }
    }
    let dst = third.dst();
    if first.dst() != dst && reg_live_after(raw, out_vals, i + 3, first.dst()) {
        return None;
    }
    if second.dst() != dst && reg_live_after(raw, out_vals, i + 3, second.dst()) {
        return None;
    }
    Some(RawOp {
        kind: K_LEN2,
        width: 1,
        dst,
        lanes: 1,
        a: [x, RVal::Unused, RVal::Unused, RVal::Unused],
        b: [y, RVal::Unused, RVal::Unused, RVal::Unused],
        c: [RVal::Unused; 4],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// Fuses `clamp((a - b) / c, 0, 1)` when the clamp bounds are literal `0.0` and `1.0`.
fn fuse_sub_div_clamp(
    first: RawOp,
    second: RawOp,
    third: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Option<RawOp> {
    if first.kind() != K_SUB
        || first.width != 1
        || first.lanes != 1
        || second.kind() != K_DIV
        || second.width != 1
        || second.lanes != 1
        || third.kind() != K_CLAMP
        || third.width != 1
        || third.lanes != 1
    {
        return None;
    }
    if second.a()[0] != RVal::Temp(first.dst()) || third.a()[0] != RVal::Temp(second.dst()) {
        return None;
    }
    let const_bits = |v: RVal| -> Option<u32> {
        match v {
            RVal::Const(slot) if usize::from(slot) < MAX_TAPE_CONSTS => {
                Some(consts[slot as usize].to_bits())
            }
            _ => None,
        }
    };
    if const_bits(third.b()[0]) != Some(0.0f32.to_bits())
        || const_bits(third.c()[0]) != Some(1.0f32.to_bits())
    {
        return None;
    }
    if matches!(second.b()[0], RVal::Temp(r) if r == first.dst()) {
        return None;
    }
    let dst = third.dst();
    if first.dst() != dst && reg_live_after(raw, out_vals, i + 3, first.dst()) {
        return None;
    }
    if second.dst() != dst && reg_live_after(raw, out_vals, i + 3, second.dst()) {
        return None;
    }
    Some(RawOp {
        kind: K_SUB_DIV_CLAMP,
        width: 1,
        dst,
        lanes: 1,
        a: [first.a()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        b: [first.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        c: [second.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// Fuses `VecBinS` multiply with a following scalar add/sub or multiply on the same lanes.
fn fuse_vmul_pair(
    first: RawOp,
    second: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
) -> Option<RawOp> {
    if first.kind() != K_VMULS || first.width == 0 || first.width > 4 || first.lanes != first.width
    {
        return None;
    }
    let width = first.width;
    if second.width != width
        || second.lanes != width
        || !temp_run(&second.a(), width, first.dst())
        || !runs_disjoint(
            first.dst(),
            u16::from(width),
            second.dst(),
            u16::from(width),
        )
    {
        return None;
    }
    let kind = match second.kind() {
        K_EXT => match second.imm {
            EXT_VADDS => K_VMUL_ADD,
            EXT_VSUBS => K_VMUL_SUB,
            EXT_VSUBR => K_VMUL_SUBR,
            _ => return None,
        },
        K_VMULS => K_VMUL_MUL,
        _ => return None,
    };
    if matches!(second.b()[0], RVal::Temp(r) if r >= first.dst() && r < first.dst() + u16::from(width))
    {
        return None;
    }
    if run_live_after(raw, out_vals, i + 2, first.dst(), width) {
        return None;
    }
    Some(RawOp {
        kind,
        width,
        dst: second.dst(),
        lanes: width,
        a: first.a(),
        b: first.b(),
        c: [second.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// Second destination register of a `SinCos` op, stored in its unused `d[0]` slot.
fn op_dst2(op: &RawOp) -> Option<u16> {
    if op.kind() != R_SINCOS {
        return None;
    }
    match op.d[0] {
        RVal::Temp(r) => Some(r),
        _ => None,
    }
}

/// True when a raw op writes `reg`.
fn op_writes(op: &RawOp, reg: u16) -> bool {
    (reg >= op.dst() && reg < op.dst() + u16::from(op.lanes))
        || op_dst2(op).is_some_and(|d| d == reg)
}

/// Index of the last op before `before` that writes `reg`.
fn last_write(raw: &[RawOp], before: usize, reg: u16) -> Option<usize> {
    (0..before).rev().find(|&i| op_writes(&raw[i], reg))
}

/// True when an op in `start..end` writes `reg`.
fn written_between(raw: &[RawOp], start: usize, end: usize, reg: u16) -> bool {
    raw[start..end].iter().any(|op| op_writes(op, reg))
}

/// Resolves a `Neg` temp source to its operand; `None` when it is not a plain negation.
fn neg_source(raw: &[RawOp], before: usize, v: RVal) -> Option<RVal> {
    let RVal::Temp(s) = v else { return None };
    let d = last_write(raw, before, s)?;
    let op = &raw[d];
    if op.kind() != K_NEG || op.width != 1 || op.lanes != 1 || op.dst() != s {
        return None;
    }
    let x = op.a()[0];
    if x == RVal::Unused || x == RVal::Temp(s) {
        return None;
    }
    if let RVal::Temp(r) = x {
        if written_between(raw, d + 1, before, r) {
            return None;
        }
    }
    Some(x)
}

#[derive(Clone, Copy)]
struct UvCoord {
    base: RVal,
    delta: RVal,
    sub: bool,
}

/// Resolves a sample coordinate to a base source plus an optional scalar offset.
fn resolve_uv_coord(raw: &[RawOp], i: usize, v: RVal) -> Option<UvCoord> {
    if v == RVal::Unused {
        return None;
    }
    let RVal::Temp(t) = v else {
        return Some(UvCoord {
            base: v,
            delta: RVal::Unused,
            sub: false,
        });
    };
    let plain = UvCoord {
        base: v,
        delta: RVal::Unused,
        sub: false,
    };
    let Some(d) = last_write(raw, i, t) else {
        return Some(plain);
    };
    let op = &raw[d];
    if op.kind() == K_NEG && op.width == 1 && op.lanes == 1 && op.dst() == t {
        return None;
    }
    if !matches!(op.kind(), K_ADD | K_SUB) || op.width != 1 || op.lanes != 1 || op.dst() != t {
        return Some(plain);
    }
    let base = op.a()[0];
    let mut delta = op.b()[0];
    if base == RVal::Unused
        || delta == RVal::Unused
        || base == RVal::Temp(t)
        || delta == RVal::Temp(t)
    {
        return None;
    }
    for operand in [base, delta] {
        if let RVal::Temp(r) = operand {
            if written_between(raw, d + 1, i, r) {
                return None;
            }
        }
    }
    let mut sub = op.kind() == K_SUB;
    if let Some(x) = neg_source(raw, i, delta) {
        if x == RVal::Temp(t) || x == RVal::Unused {
            return None;
        }
        if let RVal::Temp(r) = x {
            if written_between(raw, d + 1, i, r) {
                return None;
            }
        }
        delta = x;
        sub = !sub;
    }
    Some(UvCoord { base, delta, sub })
}

/// Resolves the `(u, v)` sample coordinates, fusing a 2-lane `VADD`/`VSUB` offset pair as
/// well as scalar offset ops.
#[inline(never)]
fn resolve_uv_pair(
    raw: &[RawOp],
    i: usize,
    u_src: RVal,
    v_src: RVal,
) -> Option<(UvCoord, UvCoord)> {
    if let (RVal::Temp(tu), RVal::Temp(tv)) = (u_src, v_src) {
        if tu != tv && (tu == tv.wrapping_add(1) || tv == tu.wrapping_add(1)) {
            let base_t = tu.min(tv);
            if let Some(d) = last_write(raw, i, base_t) {
                let op = raw[d];
                let vector = matches!(op.kind(), K_VADD | K_VSUB) && op.width == 2 && op.lanes == 2;
                if vector && op.dst() == base_t && last_write(raw, i, base_t + 1) == Some(d) {
                    let u_lane = if tu == base_t { 0 } else { 1 };
                    let v_lane = 1 - u_lane;
                    let mut coords = [UvCoord {
                        base: RVal::Unused,
                        delta: RVal::Unused,
                        sub: false,
                    }; 2];
                    for (lane, slot) in coords.iter_mut().enumerate() {
                        let base = op.a()[lane];
                        let mut delta = op.b()[lane];
                        if base == RVal::Unused || delta == RVal::Unused {
                            return None;
                        }
                        for operand in [base, delta] {
                            if let RVal::Temp(r) = operand {
                                if r == base_t || r == base_t + 1 {
                                    return None;
                                }
                                if written_between(raw, d + 1, i, r) {
                                    return None;
                                }
                            }
                        }
                        let mut sub = op.kind() == K_VSUB;
                        if let Some(x) = neg_source(raw, i, delta) {
                            if x == RVal::Unused {
                                return None;
                            }
                            if let RVal::Temp(r) = x {
                                if r == base_t || r == base_t + 1 {
                                    return None;
                                }
                                if written_between(raw, d + 1, i, r) {
                                    return None;
                                }
                            }
                            delta = x;
                            sub = !sub;
                        }
                        *slot = UvCoord { base, delta, sub };
                    }
                    return Some((coords[u_lane], coords[v_lane]));
                }
            }
        }
    }
    let u = resolve_uv_coord(raw, i, u_src)?;
    let v = resolve_uv_coord(raw, i, v_src)?;
    Some((u, v))
}

/// True when any lane of a run written at `base` is read after `start`.
fn run_live_after(raw: &[RawOp], out_vals: &[RVal; 4], start: usize, base: u16, lanes: u8) -> bool {
    (0..u16::from(lanes)).any(|k| reg_live_after(raw, out_vals, start, base + k))
}

/// Fuses scalar or 2-lane vector UV offset arithmetic into fused sample ops and drops dead
/// offset ops.
pub(super) fn fuse_uv_offsets(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut deltas: [RVal; MAX_UV_DELTAS] = [RVal::Unused; MAX_UV_DELTAS];
    let mut num_deltas = 0usize;
    let mut has_zero = false;
    let mut any_shifted = false;
    let mut resolved: Vec<(usize, UvCoord, UvCoord)> = Vec::new();
    for i in 0..raw.len() {
        let op = raw[i];
        let fused = matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD);
        if !fused || op.width == 0 || op.width > 4 || op.lanes != op.width {
            continue;
        }
        let Some((u, v)) = resolve_uv_pair(raw, i, op.a()[0], op.b()[0]) else {
            continue;
        };
        if u.delta != RVal::Unused || v.delta != RVal::Unused {
            any_shifted = true;
        }
        resolved.push((i, u, v));
    }
    if !any_shifted {
        return;
    }
    for (i, u, v) in resolved {
        if u.delta == RVal::Unused && v.delta == RVal::Unused {
            continue;
        }
        let mut need = 0usize;
        for delta in [u.delta, v.delta] {
            if delta != RVal::Unused && !deltas[..num_deltas].contains(&delta) {
                need += 1;
            }
        }
        let need_zero = (u.delta == RVal::Unused || v.delta == RVal::Unused) && !has_zero;
        if need_zero {
            need += 1;
        }
        if num_deltas + need > MAX_UV_DELTAS {
            continue;
        }
        for delta in [u.delta, v.delta] {
            if delta != RVal::Unused && !deltas[..num_deltas].contains(&delta) {
                deltas[num_deltas] = delta;
                num_deltas += 1;
            }
        }
        if need_zero {
            has_zero = true;
            num_deltas += 1;
        }
        raw[i].a[0] = u.base;
        raw[i].b[0] = v.base;
        raw[i].du = u.delta;
        raw[i].dv = v.delta;
        raw[i].imm |= UV_PATH_BIT;
        if u.delta != RVal::Unused && u.sub {
            raw[i].imm |= 8;
        }
        if v.delta != RVal::Unused && v.sub {
            raw[i].imm |= 16;
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < raw.len() {
            let op = raw[i];
            let scalar =
                matches!(op.kind(), K_ADD | K_SUB | K_NEG) && op.width == 1 && op.lanes == 1;
            let vector = matches!(op.kind(), K_VADD | K_VSUB) && op.width == 2 && op.lanes == 2;
            if (scalar || vector) && !run_live_after(raw, out_vals, i + 1, op.dst(), op.lanes) {
                raw.remove(i);
                changed = true;
            } else {
                i += 1;
            }
        }
    }
}

/// Marks each read whose value dies at its op.
#[inline(never)]
fn mark_dead_reads(raw: &[RawOp], num_regs: usize, out_vals: &[RVal; 4]) -> Vec<u16> {
    let mut next = vec![usize::MAX; num_regs];
    for v in out_vals {
        if let RVal::Temp(r) = v {
            if let Some(slot) = next.get_mut(*r as usize) {
                *slot = raw.len();
            }
        }
    }
    let mut dead = vec![0u16; raw.len()];
    let mut reads = [0u16; 16];
    for i in (0..raw.len()).rev() {
        let op = &raw[i];
        let n = raw_reads(op, &mut reads);
        for (bit, &r) in reads[..n].iter().enumerate() {
            if next.get(r as usize).copied() == Some(usize::MAX) {
                dead[i] |= 1 << bit;
            }
            if let Some(slot) = next.get_mut(r as usize) {
                *slot = i;
            }
        }
        for k in 0..op.lanes as u16 {
            let r = op.dst() + k;
            // An in-place op still reads the old value of a destination lane before writing it.
            if !reads[..n].contains(&r) {
                if let Some(slot) = next.get_mut(r as usize) {
                    *slot = usize::MAX;
                }
            }
        }
        if let Some(dst2) = op_dst2(op) {
            if !reads[..n].contains(&dst2) {
                if let Some(slot) = next.get_mut(dst2 as usize) {
                    *slot = usize::MAX;
                }
            }
        }
    }
    dead
}

/// Emits one K_LOAD per contiguous run of up to four set source bits.
#[inline(never)]
fn emit_hoist_group(
    tag: u8,
    mut mask: u64,
    tape: &mut MicroTape,
    op_len: &mut usize,
    next_slot: &mut u8,
) -> Option<()> {
    while mask != 0 {
        let start = mask.trailing_zeros() as usize;
        let run = (!(mask >> start)).trailing_zeros() as usize;
        let count = run.min(4);
        if tag == SRC_INPUT {
            tape.inputs = tape.inputs.max((start + count) as u8);
        } else if tag == SRC_UNIFORM {
            tape.uniforms = tape.uniforms.max((start + count) as u16);
        }
        let width_bits = (count as u8 - 1) & 3;
        push_op(
            tape,
            op_len,
            MicroOp::new(
                K_LOAD | (width_bits << 5),
                *next_slot,
                (tag << 6) | start as u8,
                0,
                0,
            ),
        )?;
        *next_slot += count as u8;
        mask &= !(((1u64 << count) - 1) << start);
    }
    Some(())
}

/// Emits the hoisted source load ops and returns the next free temp slot.
#[inline(never)]
fn emit_hoist_ops(tape: &mut MicroTape, op_len: &mut usize, hoist: &Hoist) -> Option<u8> {
    let mut next_slot = 0u8;
    emit_hoist_group(SRC_INPUT, hoist.input, tape, op_len, &mut next_slot)?;
    emit_hoist_group(SRC_UNIFORM, hoist.uniform, tape, op_len, &mut next_slot)?;
    emit_hoist_group(SRC_CONST, hoist.constant, tape, op_len, &mut next_slot)?;
    Some(next_slot)
}

/// Adds or finds one UV delta operand byte in the tape's compact table.
fn delta_slot(deltas: &mut [u8; MAX_UV_DELTAS], count: &mut usize, byte: u8) -> Option<u8> {
    for (i, &d) in deltas.iter().enumerate().take(*count) {
        if d == byte {
            return Some(i as u8);
        }
    }
    if *count >= MAX_UV_DELTAS {
        return None;
    }
    deltas[*count] = byte;
    let id = *count as u8;
    *count += 1;
    Some(id)
}

/// Encodes every raw op into `tape`, resolving operands through the temp map and hoist slots.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn encode_tape_ops(
    raw: &[RawOp],
    dead: &[u16],
    num_regs: usize,
    out_vals: [RVal; 4],
    hoist: &Hoist,
    samples: u8,
    tape: &mut MicroTape,
    op_len: &mut usize,
    used: &mut u32,
) -> Option<()> {
    let mut map = vec![u8::MAX; num_regs];
    let mut reads = [0u16; 16];
    let mut inputs = tape.inputs;
    let mut uniforms = tape.uniforms;
    let mut uv_count = 0usize;
    let mut delta_count = 0usize;
    for (i, op) in raw.iter().enumerate() {
        let lanes = operand_lanes(op.kind(), op.width);
        let mut gather = 0u32;
        let high_load = if op.kind() == K_LOAD {
            match op.a()[0] {
                RVal::Uniform(idx) if idx >= 64 => Some((idx, op.width)),
                _ => None,
            }
        } else {
            None
        };
        let a = if let Some((idx, width)) = high_load {
            let top = idx.checked_add(u16::from(width) - 1)?;
            if usize::from(top) >= KLOAD_UNIFORM_LIMIT {
                return None;
            }
            for k in 1..usize::from(width) {
                if op.a()[k] != RVal::Uniform(idx + k as u16) {
                    return None;
                }
            }
            uniforms = uniforms.max(top + 1);
            (SRC_UNIFORM << 6) | (idx & 63) as u8
        } else {
            enc_run(
                &op.a(),
                lanes[0],
                &map,
                hoist,
                &mut inputs,
                &mut uniforms,
                used,
                &mut gather,
                tape,
                op_len,
            )?
        };
        let b = enc_run(
            &op.b(),
            lanes[1],
            &map,
            hoist,
            &mut inputs,
            &mut uniforms,
            used,
            &mut gather,
            tape,
            op_len,
        )?;
        let c = enc_run(
            &op.c(),
            lanes[2],
            &map,
            hoist,
            &mut inputs,
            &mut uniforms,
            used,
            &mut gather,
            tape,
            op_len,
        )?;
        let fused_sample = matches!(op.kind(), K_SAMPLE2D_MADD | K_SAMPLE2D_MULS);
        let uv = fused_sample && op.imm & UV_PATH_BIT != 0;
        if uv {
            let mut coord = |delta: RVal, sub: bool| -> Option<u8> {
                let byte = if delta == RVal::Unused {
                    ZERO_DELTA_BYTE
                } else {
                    enc_scalar(delta, &map, hoist, &mut inputs, &mut uniforms)?
                };
                let id = delta_slot(&mut tape.uv_deltas, &mut delta_count, byte)?;
                Some(id | if delta != RVal::Unused && sub { 8 } else { 0 })
            };
            let un = coord(op.du, op.imm & 8 != 0)?;
            let vn = coord(op.dv, op.imm & 16 != 0)?;
            if uv_count >= MAX_TAPE_SAMPLES as usize {
                return None;
            }
            tape.uv_ops[uv_count] = un | (vn << 4);
            uv_count += 1;
        }
        let dst2 = op_dst2(op);
        let alloc_lanes = if dst2.is_some() { 2 } else { op.lanes };
        let base = if op.kind() == K_SAMPLE2D_MADD {
            let acc = run_is_contiguous(&op.d, lanes[3], &map)?;
            if acc >= 64 {
                return None;
            }
            acc
        } else {
            alloc_run(*used, alloc_lanes)?
        };
        // Allocate before releasing, so a source never shares a run with its own result.
        for k in 0..op.lanes as u16 {
            if let Some(slot) = map.get_mut(op.dst() as usize + k as usize) {
                if *slot != u8::MAX {
                    *used &= !(1u32 << *slot);
                }
            }
        }
        if let Some(dst2) = dst2 {
            if let Some(slot) = map.get_mut(dst2 as usize) {
                if *slot != u8::MAX {
                    *used &= !(1u32 << *slot);
                }
            }
        }
        let width_bits = op.width.saturating_sub(1) & 3;
        let c_byte = if let Some((idx, _)) = high_load {
            (idx >> 6) as u8
        } else if matches!(op.kind(), K_SAMPLE2D | K_DISCARD_CMP | K_CMP | K_EXT) {
            op.imm
        } else {
            c
        };
        let sub_bit = if op.kind() == K_NORM3_BIN && op.imm != 0 {
            1u8 << 7
        } else {
            0
        };
        let ext = match op.kind() {
            R_REFLECT3 => Some((K_EXT | (2 << 5), b, EXT_REFLECT3)),
            R_SINCOS => Some((K_EXT | (1 << 5), 0, EXT_SINCOS)),
            R_SAMPLE2D_LOD => Some((K_EXT | (3 << 5), op.imm, EXT_SAMPLE2D_LOD)),
            R_SAMPLE_CUBE => Some((K_EXT | (3 << 5), op.imm, EXT_SAMPLE_CUBE)),
            R_SAMPLE_CUBE_LOD => Some((K_EXT | (3 << 5), op.imm, EXT_SAMPLE_CUBE_LOD)),
            R_SAMPLE2D_SHADOW => Some((K_EXT, op.imm, EXT_SAMPLE2D_SHADOW)),
            _ => None,
        };
        let (kind, b_byte, c_byte) = match ext {
            Some((kind, b_byte, c_byte)) => (kind, b_byte, c_byte),
            None => (
                op.kind() | (width_bits << 5) | if uv { 1u8 << 7 } else { 0 } | sub_bit,
                b,
                c_byte,
            ),
        };
        let dst_bits = if fused_sample {
            base | ((op.imm & 7) << 5)
        } else {
            base
        };
        push_op(
            tape,
            op_len,
            MicroOp::new(kind, dst_bits, a, b_byte, c_byte),
        )?;
        if !fused_sample {
            *used |= run_mask(base, alloc_lanes);
            for k in 0..op.lanes as u16 {
                *map.get_mut(op.dst() as usize + k as usize)? = base + k as u8;
            }
            if let Some(dst2) = dst2 {
                *map.get_mut(dst2 as usize)? = base + 1;
            }
        }
        let n = raw_reads(op, &mut reads);
        for (bit, &r) in reads[..n].iter().enumerate() {
            if dead[i] & (1 << bit) == 0 {
                continue;
            }
            if let Some(slot) = map.get_mut(r as usize) {
                if *slot != u8::MAX {
                    *used &= !(1u32 << *slot);
                    *slot = u8::MAX;
                }
            }
        }
        if fused_sample {
            // Bind the result after releasing sources, which may share an IR register.
            *used |= run_mask(base, op.lanes);
            for k in 0..op.lanes as u16 {
                *map.get_mut(op.dst() as usize + k as usize)? = base + k as u8;
            }
        }
        // Gathered operand copies live only for this op, so later ops can reuse them.
        *used &= !gather;
    }
    for (ch, value) in out_vals.into_iter().enumerate() {
        tape.out[ch] = enc_src(value, 1, &map, &mut inputs, &mut uniforms)?;
    }
    tape.inputs = inputs;
    tape.uniforms = uniforms;
    let mut max_temp = 1u8;
    let mut needs_scratch = false;
    let mut has_fused = false;
    let mut uses_aux = false;
    let mut two_d_samples = 0u8;
    for op in &tape.ops[..*op_len] {
        let kind = op.kind() & 0x1f;
        let width = usize::from((op.kind() >> 5) & 3) + 1;
        let dst = op.dst() & (MAX_TEMPS as u8 - 1);
        let ext = kind == K_DOT3_MAX && op.kind() & 0x80 != 0;
        if matches!(kind, K_SAMPLE2D | K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) {
            two_d_samples = two_d_samples.saturating_add(1);
        }
        if ext
            && matches!(
                op.c(),
                EXT_DFDX | EXT_DFDY | EXT_FWIDTH | EXT_FRAG_X | EXT_FRAG_Y
            )
        {
            uses_aux = true;
        }
        let lanes = if ext {
            width as u8
        } else {
            match kind {
                K_DISCARD_IF | K_DISCARD_CMP => 0,
                K_DOT3 | K_DOT3_MAX => 1,
                K_NORM3 | K_NORM3_BIN => 3,
                K_SAMPLE2D => 4,
                K_SAMPLE2D_MADD | K_SAMPLE2D_MULS => width as u8,
                K_VADD | K_VSUB | K_VMUL | K_VMULS | K_VFMADD | K_VFMADDS | K_LOAD | K_DIV
                | K_MAX | K_MIN | K_SELECT | K_POW => width as u8,
                K_MUL if op.kind() & 0x80 != 0 => width as u8,
                K_MUL => 1,
                _ => 1,
            }
        };
        if lanes > 0 {
            max_temp = max_temp.max(dst.saturating_add(lanes).min(MAX_TEMPS as u8));
        }
        if matches!(kind, K_SAMPLE2D_MADD | K_SAMPLE2D_MULS) {
            has_fused = true;
            if op.kind() & 0x80 != 0 || (op.a() < 64 && op.b() < 64) {
                needs_scratch = true;
            }
        }
    }
    // Fused sample ops reserve the last four temp slots, so a tape that cannot fit its
    // scratch lanes inside MAX_TEMPS stays on the VM.
    if needs_scratch && max_temp > (MAX_TEMPS - 4) as u8 {
        return None;
    }
    // Unfused ALU tapes with many outlined ops keep the VM's packed fast path. Sample tapes
    // are exempt because the VM samples through cold escapes, so a wide tape still beats it.
    if !has_fused && samples == 0 && *op_len > MAX_WIDE_UNFUSED_OPS {
        return None;
    }
    tape.len = *op_len as u8;
    tape.num_temps = max_temp;
    if needs_scratch {
        tape.flags |= FLAG_NEEDS_SCRATCH;
    }
    if has_fused {
        tape.flags |= FLAG_HAS_FUSED;
    }
    if uses_aux {
        tape.flags |= FLAG_USES_AUX;
    }
    if two_d_samples >= 2 {
        tape.flags |= FLAG_MULTI_SAMPLE;
    }
    tape.uv_delta_count = delta_count as u8;
    if let Some(new_max) = compact_tape_temps(tape, *op_len) {
        tape.num_temps = new_max;
    }
    Some(())
}

/// Which operand byte of a micro-op carries a temporary run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TempField {
    A,
    B,
    C,
    /// The destination run read back in place by a fused accumulate op.
    Dst,
}

/// One temporary run read or written by a micro-op, with the event id per lane.
#[derive(Clone, Copy)]
struct TempRun {
    field: TempField,
    base: u8,
    lanes: u8,
    events: [u16; 4],
}

impl TempRun {
    const NONE: Self = Self {
        field: TempField::A,
        base: 0,
        lanes: 0,
        events: [0; 4],
    };
}

/// Decoded temporary reads and writes of one micro-op.
#[derive(Clone, Copy)]
struct OpTemps {
    reads: [TempRun; 8],
    read_count: u8,
    write: Option<TempRun>,
}

impl OpTemps {
    const NONE: Self = Self {
        reads: [TempRun::NONE; 8],
        read_count: 0,
        write: None,
    };
}

/// One temporary value written by a micro-op and its live range.
struct TempEvent {
    old_start: u8,
    lanes: u8,
    start: usize,
    ends: [usize; 4],
}

impl TempEvent {
    fn touch(&mut self, slot: u8, at: usize) {
        if slot >= self.old_start && slot < self.old_start + self.lanes {
            let lane = usize::from(slot - self.old_start);
            self.ends[lane] = self.ends[lane].max(at);
        }
    }
}

/// A contiguous run of temporary events that must stay adjacent after compaction.
struct TempGroup {
    old_start: u8,
    width: u8,
    start: usize,
    new_base: u8,
}

fn temp_read(
    field: TempField,
    src: u8,
    lanes: u8,
    reads: &mut [TempRun; 8],
    count: &mut usize,
) -> Option<()> {
    if lanes == 0 || src >= 64 {
        return Some(());
    }
    if lanes > 4 || usize::from(src & 63) + usize::from(lanes) > MAX_TEMPS {
        return None;
    }
    let slot = reads.get_mut(*count)?;
    *slot = TempRun {
        field,
        base: src & 63,
        lanes,
        events: [0; 4],
    };
    *count += 1;
    Some(())
}

/// Decodes the temporary runs one micro-op reads and writes, matching the evaluator arms.
fn decode_op_temps(op: &MicroOp) -> Option<OpTemps> {
    let full = op.kind();
    let kind = full & 0x1f;
    let width = ((full >> 5) & 3) + 1;
    let flag = full & 0x80 != 0;
    let mut out = OpTemps::NONE;
    let mut count = 0usize;
    {
        let mut push = |field: TempField, src: u8, lanes: u8| -> Option<()> {
            temp_read(field, src, lanes, &mut out.reads, &mut count)
        };
        let mut write = |base: u8, lanes: u8| -> Option<()> {
            if lanes == 0 {
                return Some(());
            }
            if lanes > 4 || usize::from(base) + usize::from(lanes) > MAX_TEMPS {
                return None;
            }
            out.write = Some(TempRun {
                field: TempField::Dst,
                base,
                lanes,
                events: [0; 4],
            });
            Some(())
        };
        match kind {
            K_MOV | K_NEG => {
                push(TempField::A, op.a(), 1)?;
                write(op.dst(), 1)?;
            }
            K_CMP | K_AND => {
                push(TempField::A, op.a(), 1)?;
                push(TempField::B, op.b(), 1)?;
                write(op.dst(), 1)?;
            }
            K_ADD | K_SUB | K_MUL | K_DIV | K_MAX | K_MIN => {
                if flag && kind == K_MIN {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), 1)?;
                    push(TempField::C, op.c(), 1)?;
                    write(op.dst(), width)?;
                } else if flag && (kind == K_MUL || kind == K_DIV) {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), width)?;
                    push(TempField::C, op.c(), width)?;
                    write(op.dst(), width)?;
                } else if flag {
                    return None;
                } else if width == 1 {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                    write(op.dst(), 1)?;
                } else {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), width)?;
                    write(op.dst(), width)?;
                }
            }
            K_VADD | K_VSUB | K_VMUL | K_VMULS => {
                if flag {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), 1)?;
                    push(TempField::C, op.c(), 1)?;
                    write(op.dst(), width)?;
                } else if kind == K_VMULS {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), 1)?;
                    write(op.dst(), width)?;
                } else {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), width)?;
                    write(op.dst(), width)?;
                }
            }
            K_VFMADD => {
                push(TempField::A, op.a(), width)?;
                push(TempField::B, op.b(), width)?;
                push(TempField::C, op.c(), width)?;
                write(op.dst(), width)?;
            }
            K_VFMADDS => {
                push(TempField::A, op.a(), width)?;
                push(TempField::B, op.b(), 1)?;
                push(TempField::C, op.c(), width)?;
                write(op.dst(), width)?;
            }
            K_SELECT => {
                if flag {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), width)?;
                    push(TempField::C, op.c(), width)?;
                    write(op.dst(), width)?;
                } else {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                    push(TempField::C, op.c(), 1)?;
                    write(op.dst(), 1)?;
                }
            }
            K_CLAMP => {
                push(TempField::A, op.a(), 1)?;
                push(TempField::B, op.b(), 1)?;
                push(TempField::C, op.c(), 1)?;
                write(op.dst(), 1)?;
            }
            K_POW => {
                if flag {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), width)?;
                    push(TempField::C, op.c(), 1)?;
                    write(op.dst(), width)?;
                } else {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                    write(op.dst(), 1)?;
                }
            }
            K_MULADD => {
                if flag {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                    push(TempField::C, op.c(), 1)?;
                    write(op.dst(), 1)?;
                } else {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), 1)?;
                    push(TempField::C, op.c(), width)?;
                    write(op.dst(), width)?;
                }
            }
            K_SQRT | K_RSQRT => {
                if kind == K_SQRT && flag {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                } else {
                    push(TempField::A, op.a(), 1)?;
                }
                write(op.dst(), 1)?;
            }
            K_DOT3 => {
                push(TempField::A, op.a(), 3)?;
                push(TempField::B, op.b(), 3)?;
                write(op.dst(), 1)?;
            }
            K_NORM3 => {
                push(TempField::A, op.a(), 3)?;
                write(op.dst(), 3)?;
            }
            K_NORM3_BIN => {
                push(TempField::A, op.a(), 3)?;
                push(TempField::B, op.b(), 3)?;
                write(op.dst(), 3)?;
            }
            K_DOT3_MAX if !flag => {
                push(TempField::A, op.a(), 3)?;
                push(TempField::B, op.b(), 3)?;
                push(TempField::C, op.c(), 1)?;
                write(op.dst(), 1)?;
            }
            K_DOT3_MAX => match op.c() {
                EXT_REFLECT3 => {
                    push(TempField::A, op.a(), 3)?;
                    push(TempField::B, op.b(), 3)?;
                    write(op.dst(), 3)?;
                }
                EXT_SINCOS => {
                    push(TempField::A, op.a(), 1)?;
                    write(op.dst(), 2)?;
                }
                EXT_SAMPLE2D_LOD | EXT_SAMPLE_CUBE | EXT_SAMPLE2D_SHADOW => {
                    push(TempField::A, op.a(), 3)?;
                    write(op.dst(), width)?;
                }
                EXT_SAMPLE_CUBE_LOD => {
                    push(TempField::A, op.a(), 4)?;
                    write(op.dst(), width)?;
                }
                EXT_MUL_SIN | EXT_MUL_COS => {
                    push(TempField::A, op.a(), 1)?;
                    push(TempField::B, op.b(), 1)?;
                    write(op.dst(), 1)?;
                }
                EXT_VADDS | EXT_VSUBS | EXT_VSUBR | EXT_VMAXS | EXT_VMINS | EXT_VDIVS
                | EXT_VSTEPS | EXT_VSTEPR | EXT_VDIVR => {
                    push(TempField::A, op.a(), width)?;
                    push(TempField::B, op.b(), 1)?;
                    write(op.dst(), width)?;
                }
                EXT_VNEG..=EXT_VCOS => {
                    push(TempField::A, op.a(), width)?;
                    write(op.dst(), width)?;
                }
                EXT_SIN | EXT_COS | EXT_ABS | EXT_FLOOR | EXT_FRACT | EXT_EXP | EXT_EXP2
                | EXT_LOG | EXT_LOG2 | EXT_DFDX | EXT_DFDY | EXT_FWIDTH => {
                    push(TempField::A, op.a(), 1)?;
                    write(op.dst(), 1)?;
                }
                EXT_FRAG_X | EXT_FRAG_Y => {
                    write(op.dst(), 1)?;
                }
                _ => return None,
            },
            K_SAMPLE2D => {
                push(TempField::A, op.a(), 1)?;
                push(TempField::B, op.b(), 1)?;
                write(op.dst(), 4)?;
            }
            K_SAMPLE2D_MULS | K_SAMPLE2D_MADD => {
                let base = op.dst() & 31;
                push(TempField::A, op.a(), 1)?;
                push(TempField::B, op.b(), 1)?;
                push(TempField::C, op.c(), 1)?;
                if kind == K_SAMPLE2D_MADD {
                    push(TempField::Dst, base, width)?;
                }
                write(base, width)?;
            }
            K_LOAD => {
                write(op.dst(), width)?;
            }
            K_DISCARD_IF => {
                push(TempField::A, op.a(), 1)?;
            }
            K_DISCARD_CMP => {
                push(TempField::A, op.a(), 1)?;
                push(TempField::B, op.b(), 1)?;
            }
            _ => return None,
        }
    }
    out.read_count = count as u8;
    Some(out)
}

fn uf_find(parent: &mut [u16], x: u16) -> u16 {
    let mut root = x;
    while parent[usize::from(root)] != root {
        root = parent[usize::from(root)];
    }
    let mut cur = x;
    while parent[usize::from(cur)] != root {
        let next = parent[usize::from(cur)];
        parent[usize::from(cur)] = root;
        cur = next;
    }
    root
}

fn uf_union(parent: &mut [u16], a: u16, b: u16) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        parent[usize::from(rb)] = ra;
    }
}

fn map_temp_slot(
    old_slot: u8,
    event: u16,
    events: &[TempEvent],
    event_group: &[u16],
    groups: &[TempGroup],
    limit: usize,
) -> Option<u8> {
    let e = events.get(usize::from(event))?;
    if old_slot < e.old_start || old_slot >= e.old_start.checked_add(e.lanes)? {
        return None;
    }
    let group = *event_group.get(usize::from(event))?;
    let grp = groups.get(usize::from(group))?;
    if old_slot < grp.old_start || old_slot >= grp.old_start.checked_add(grp.width)? {
        return None;
    }
    let slot = usize::from(grp.new_base) + usize::from(old_slot - grp.old_start);
    (slot < limit).then_some(slot as u8)
}

fn map_temp_run(
    run: &TempRun,
    events: &[TempEvent],
    event_group: &[u16],
    groups: &[TempGroup],
    limit: usize,
) -> Option<u8> {
    let mut base = None;
    for k in 0..usize::from(run.lanes) {
        let old_slot = run.base.checked_add(k as u8)?;
        let slot = map_temp_slot(old_slot, run.events[k], events, event_group, groups, limit)?;
        match base {
            None => base = Some(slot),
            Some(b) if usize::from(b) + k == usize::from(slot) => {}
            _ => return None,
        }
    }
    base
}

/// Renumbers tape temporaries over their live ranges so dense indices fit the 16-temp path.
fn compact_tape_temps(tape: &mut MicroTape, op_len: usize) -> Option<u8> {
    let ops = &tape.ops[..op_len];
    if ops.is_empty() {
        return None;
    }
    let mut current = [u16::MAX; MAX_TEMPS];
    let mut events: Vec<TempEvent> = Vec::new();
    let mut parent: Vec<u16> = Vec::new();
    let mut metas: Vec<OpTemps> = Vec::with_capacity(ops.len());
    let mut delta_events = [None; MAX_UV_DELTAS];
    let mut out_events = [None; 4];
    let mut uv_i = 0usize;
    for (i, op) in ops.iter().enumerate() {
        let mut access = decode_op_temps(op)?;
        let kind = op.kind() & 0x1f;
        let fused_sample = matches!(kind, K_SAMPLE2D_MULS | K_SAMPLE2D_MADD);
        if fused_sample && op.kind() & 0x80 != 0 {
            let packed = *tape.uv_ops.get(uv_i)?;
            uv_i += 1;
            for nibble in [packed & 0x0f, packed >> 4] {
                let id = usize::from(nibble & 7);
                if id >= usize::from(tape.uv_delta_count) {
                    return None;
                }
                let byte = tape.uv_deltas[id];
                if byte >= 64 {
                    continue;
                }
                let slot = usize::from(byte & 63);
                let event = *current.get(slot)?;
                if event == u16::MAX {
                    return None;
                }
                match delta_events[id] {
                    None => delta_events[id] = Some(event),
                    Some(prev) if prev != event => return None,
                    _ => {}
                }
                let e = events.get_mut(usize::from(event))?;
                e.touch(byte & 63, i);
            }
        }
        for r in 0..usize::from(access.read_count) {
            let run = access.reads[r];
            let mut lane_events = [0u16; 4];
            for (k, slot_event) in lane_events
                .iter_mut()
                .enumerate()
                .take(usize::from(run.lanes))
            {
                let slot = usize::from(run.base) + k;
                let event = *current.get(slot)?;
                if event == u16::MAX {
                    return None;
                }
                *slot_event = event;
                let e = events.get_mut(usize::from(event))?;
                e.touch(slot as u8, i);
            }
            for k in 1..usize::from(run.lanes) {
                uf_union(&mut parent, lane_events[0], lane_events[k]);
            }
            access.reads[r].events = lane_events;
        }
        if let Some(w) = access.write {
            let in_place = (0..usize::from(access.read_count)).find(|&r| {
                let rr = access.reads[r];
                rr.field == TempField::Dst && rr.base == w.base && rr.lanes == w.lanes
            });
            if let Some(r) = in_place {
                access.write = Some(access.reads[r]);
            } else {
                let event = u16::try_from(events.len()).ok()?;
                events.push(TempEvent {
                    old_start: w.base,
                    lanes: w.lanes,
                    start: i,
                    ends: [i; 4],
                });
                parent.push(event);
                let mut lane_events = [0u16; 4];
                for (k, slot_event) in lane_events
                    .iter_mut()
                    .enumerate()
                    .take(usize::from(w.lanes))
                {
                    let slot = usize::from(w.base) + k;
                    if slot >= MAX_TEMPS {
                        return None;
                    }
                    current[slot] = event;
                    *slot_event = event;
                }
                access.write = Some(TempRun {
                    field: TempField::Dst,
                    base: w.base,
                    lanes: w.lanes,
                    events: lane_events,
                });
            }
        }
        metas.push(access);
    }
    for (id, event) in delta_events
        .iter()
        .enumerate()
        .take(usize::from(tape.uv_delta_count))
    {
        if tape.uv_deltas[id] < 64 && event.is_none() {
            return None;
        }
    }
    for (ch, &byte) in tape.out.iter().enumerate() {
        if byte >= 64 {
            continue;
        }
        let slot = usize::from(byte & 63);
        let event = *current.get(slot)?;
        if event == u16::MAX {
            return None;
        }
        out_events[ch] = Some(event);
        let e = events.get_mut(usize::from(event))?;
        e.touch(byte & 63, ops.len());
    }
    let mut roots = Vec::with_capacity(events.len());
    for ev in 0..events.len() {
        roots.push(uf_find(&mut parent, ev as u16));
    }
    let mut root_group = vec![u16::MAX; events.len()];
    let mut groups: Vec<TempGroup> = Vec::new();
    let mut lane_sums: Vec<u32> = Vec::new();
    for (ev, &root) in roots.iter().enumerate() {
        let group = if root_group[usize::from(root)] == u16::MAX {
            let index = u16::try_from(groups.len()).ok()?;
            root_group[usize::from(root)] = index;
            let e = events.get(ev)?;
            groups.push(TempGroup {
                old_start: e.old_start,
                width: e.lanes,
                start: e.start,
                new_base: 0,
            });
            lane_sums.push(0);
            index
        } else {
            root_group[usize::from(root)]
        };
        let e = events.get(ev)?;
        let grp = groups.get_mut(usize::from(group))?;
        let lo = grp.old_start.min(e.old_start);
        let hi = (u16::from(grp.old_start) + u16::from(grp.width))
            .max(u16::from(e.old_start) + u16::from(e.lanes));
        grp.old_start = lo;
        grp.width = u8::try_from(hi - u16::from(lo)).ok()?;
        grp.start = grp.start.min(e.start);
        lane_sums[usize::from(group)] += u32::from(e.lanes);
    }
    let mut event_group = Vec::with_capacity(events.len());
    for &root in &roots {
        event_group.push(root_group[usize::from(root)]);
    }
    for (g, grp) in groups.iter().enumerate() {
        if u32::from(grp.width) != lane_sums[g]
            || usize::from(grp.old_start) + usize::from(grp.width) > MAX_TEMPS
        {
            return None;
        }
    }
    let limit = if tape.needs_scratch() {
        MAX_TEMPS - 4
    } else {
        MAX_TEMPS
    };
    let mut lane_ends: Vec<Vec<usize>> = groups
        .iter()
        .map(|g| vec![g.start; usize::from(g.width)])
        .collect();
    for (ev, e) in events.iter().enumerate() {
        let group = usize::from(event_group[ev]);
        let grp = groups.get(group)?;
        let offset = usize::from(e.old_start.checked_sub(grp.old_start)?);
        for k in 0..usize::from(e.lanes) {
            let ends = lane_ends.get_mut(group)?.get_mut(offset + k)?;
            *ends = (*ends).max(e.ends[k]);
        }
    }
    let mut live: u32 = 0;
    let mut allocated = vec![false; groups.len()];
    let mut lane_live: Vec<Vec<bool>> = groups
        .iter()
        .map(|g| vec![false; usize::from(g.width)])
        .collect();
    let mut new_max = 0usize;
    for i in 0..ops.len() {
        for g in 0..groups.len() {
            if !allocated[g] {
                continue;
            }
            for k in 0..lane_live[g].len() {
                if lane_live[g][k] && lane_ends[g][k] < i {
                    lane_live[g][k] = false;
                    live &= !(1u32 << (usize::from(groups[g].new_base) + k));
                }
            }
        }
        for g in 0..groups.len() {
            if groups[g].start != i {
                continue;
            }
            let width = groups[g].width;
            if width == 0 || usize::from(width) > limit {
                return None;
            }
            let base = (0..=limit - usize::from(width))
                .find(|&base| live & run_mask(base as u8, width) == 0)?;
            live |= run_mask(base as u8, width);
            groups[g].new_base = base as u8;
            allocated[g] = true;
            for slot in lane_live[g].iter_mut() {
                *slot = true;
            }
            new_max = new_max.max(base + usize::from(width));
        }
    }
    if new_max == 0 || new_max >= usize::from(tape.num_temps) {
        return None;
    }
    for meta in &metas {
        for r in 0..usize::from(meta.read_count) {
            map_temp_run(&meta.reads[r], &events, &event_group, &groups, limit)?;
        }
        if let Some(w) = meta.write {
            map_temp_run(&w, &events, &event_group, &groups, limit)?;
        }
    }
    let mut new_deltas = tape.uv_deltas;
    for (id, slot) in new_deltas
        .iter_mut()
        .enumerate()
        .take(usize::from(tape.uv_delta_count))
    {
        let byte = tape.uv_deltas[id];
        if byte >= 64 {
            continue;
        }
        let event = delta_events[id]?;
        *slot = map_temp_slot(byte & 63, event, &events, &event_group, &groups, limit)?;
    }
    let mut new_out = tape.out;
    for (ch, slot) in new_out.iter_mut().enumerate() {
        let byte = tape.out[ch];
        if byte >= 64 {
            continue;
        }
        let event = out_events[ch]?;
        *slot = map_temp_slot(byte & 63, event, &events, &event_group, &groups, limit)?;
    }
    for (i, meta) in metas.iter().enumerate() {
        let op = tape.ops[i];
        let (mut a, mut b, mut c) = (op.a(), op.b(), op.c());
        for r in 0..usize::from(meta.read_count) {
            let run = meta.reads[r];
            let base = map_temp_run(&run, &events, &event_group, &groups, limit)?;
            match run.field {
                TempField::A => a = base,
                TempField::B => b = base,
                TempField::C => c = base,
                TempField::Dst => {}
            }
        }
        let dst = if let Some(w) = meta.write {
            let base = map_temp_run(&w, &events, &event_group, &groups, limit)?;
            (base & 0x1f) | (op.dst() & 0xe0)
        } else {
            op.dst()
        };
        tape.ops[i] = MicroOp::new(op.kind(), dst, a, b, c);
    }
    tape.uv_deltas = new_deltas;
    tape.out = new_out;
    Some(new_max as u8)
}

/// Assigns temporaries to the raw ops and packs them into `tape`.
fn encode_tape(
    raw: &[RawOp],
    num_regs: usize,
    out_vals: [RVal; 4],
    samples: u8,
    tape: &mut MicroTape,
) -> Option<()> {
    let dead = mark_dead_reads(raw, num_regs, &out_vals);
    let (in_mask, un_mask, co_mask, skip_hoist) = source_masks(raw);
    let source_count = in_mask.count_ones() + un_mask.count_ones() + co_mask.count_ones();
    let hoist = if source_count > 0 && source_count <= 8 && !skip_hoist {
        Hoist::new(in_mask, un_mask, co_mask)
    } else {
        Hoist::NONE
    };
    let mut op_len = 0usize;
    let mut used: u32 = 0;
    if hoist.input != 0 || hoist.uniform != 0 || hoist.constant != 0 {
        let next_slot = emit_hoist_ops(tape, &mut op_len, &hoist)?;
        used = if next_slot >= 32 {
            u32::MAX
        } else {
            (1u32 << next_slot) - 1
        };
    }
    encode_tape_ops(
        raw,
        &dead,
        num_regs,
        out_vals,
        &hoist,
        samples,
        tape,
        &mut op_len,
        &mut used,
    )
}

/// First run of `lanes` consecutive free temporaries.
fn alloc_run(used: u32, lanes: u8) -> Option<u8> {
    if lanes == 0 {
        return Some(0);
    }
    let lanes = lanes as usize;
    if lanes > MAX_TEMPS {
        return None;
    }
    (0..=MAX_TEMPS - lanes)
        .find(|&base| used & run_mask(base as u8, lanes as u8) == 0)
        .map(|base| base as u8)
}

fn run_mask(base: u8, lanes: u8) -> u32 {
    if lanes == 0 {
        0
    } else {
        ((1u32 << lanes) - 1) << base
    }
}

/// Appends one constant value to the compact window and returns its slot.
fn alloc_const(consts: &mut [f32; MAX_TAPE_CONSTS], next: &mut u8, value: f32) -> Option<u16> {
    let bits = value.to_bits();
    for (i, &v) in consts.iter().enumerate().take(usize::from(*next)) {
        if v.to_bits() == bits {
            return Some(i as u16);
        }
    }
    let slot = usize::from(*next);
    if slot >= MAX_TAPE_CONSTS {
        return None;
    }
    consts[slot] = value;
    *next += 1;
    Some(slot as u16)
}

/// Pushes a custom raw op after binding its destination registers to temporaries.
fn push_custom(raw: &mut Vec<RawOp>, regs: &mut [Option<RVal>], op: RawOp) -> Option<()> {
    if raw.len() >= MAX_RAW_TAPE_OPS {
        return None;
    }
    for k in 0..op.lanes as u16 {
        *regs.get_mut(op.dst as usize + k as usize)? = Some(RVal::Temp(op.dst + k));
    }
    if let Some(dst2) = op_dst2(&op) {
        if dst2 == op.dst {
            return None;
        }
        *regs.get_mut(dst2 as usize)? = Some(RVal::Temp(dst2));
    }
    raw.push(op);
    Some(())
}

/// Appends one non-control IR op to the raw tape.
fn emit_ir_op(
    op: &Op,
    fs: &CompiledShader,
    regs: &mut [Option<RVal>],
    raw: &mut Vec<RawOp>,
    consts: &mut [f32; MAX_TAPE_CONSTS],
    next_const: &mut u8,
    samples: &mut u8,
) -> Option<()> {
    match *op {
        Op::LoadInput { dst, slot } => *regs.get_mut(dst as usize)? = Some(RVal::Input(slot)),
        Op::VecLoadInput { dst, slot, count } => {
            for k in 0..count as u16 {
                *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Input(slot + k));
            }
        }
        Op::LoadConst { dst, idx } => {
            let bits = *fs.const_pool.get(idx as usize)?;
            let slot = alloc_const(consts, next_const, f32::from_bits(bits))?;
            *regs.get_mut(dst as usize)? = Some(RVal::Const(slot));
        }
        Op::Mov { dst, src } => {
            let v = src_of(regs, src)?;
            *regs.get_mut(dst as usize)? = Some(v);
        }
        Op::VecMov { count, dst, src } => {
            for k in 0..count as u16 {
                let v = src_of(regs, src + k)?;
                *regs.get_mut(dst as usize + k as usize)? = Some(v);
            }
        }
        Op::Neg { dst, src } => {
            emit_op(raw, regs, K_NEG, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Not { dst, src } => {
            emit_op(raw, regs, K_NOT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Add { dst, a, b } => {
            emit_op(raw, regs, K_ADD, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Sub { dst, a, b } => {
            emit_op(raw, regs, K_SUB, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Mul { dst, a, b } => {
            emit_op(raw, regs, K_MUL, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Div { dst, a, b } => {
            emit_op(raw, regs, K_DIV, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::MulAdd { dst, a, b, c } => {
            emit_op(raw, regs, K_MULADD, 1, dst, 1, a, b, c)?;
        }
        Op::Max { dst, a, b } => {
            emit_op(raw, regs, K_MAX, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Min { dst, a, b } => {
            emit_op(raw, regs, K_MIN, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Gt { dst, a, b }
        | Op::Lt { dst, a, b }
        | Op::Le { dst, a, b }
        | Op::Ge { dst, a, b }
        | Op::Eq { dst, a, b }
        | Op::Ne { dst, a, b } => {
            emit_op(raw, regs, K_CMP, 1, dst, 1, a, b, NO_REG)?;
            let code = match *op {
                Op::Gt { .. } => CmpOp::Gt as u8,
                Op::Lt { .. } => CmpOp::Lt as u8,
                Op::Le { .. } => CmpOp::Le as u8,
                Op::Ge { .. } => CmpOp::Ge as u8,
                Op::Eq { .. } => CmpOp::Eq as u8,
                _ => CmpOp::Ne as u8,
            };
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::And { dst, a, b } => {
            emit_op(raw, regs, K_AND, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Step { dst, edge, x } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, edge, x, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_VSTEPS;
            }
        }
        Op::Select { dst, cond, t, f } => {
            emit_op(raw, regs, K_SELECT, 1, dst, 1, cond, t, f)?;
        }
        Op::Clamp { dst, x, lo, hi } => {
            emit_op(raw, regs, K_CLAMP, 1, dst, 1, x, lo, hi)?;
        }
        Op::Pow { dst, a, b } => {
            emit_op(raw, regs, K_POW, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Sqrt { dst, src } => {
            emit_op(raw, regs, K_SQRT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Rsqrt { dst, src } => {
            emit_op(raw, regs, K_RSQRT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Floor { dst, src }
        | Op::Fract { dst, src }
        | Op::Exp { dst, src }
        | Op::Exp2 { dst, src }
        | Op::Log { dst, src }
        | Op::Log2 { dst, src } => {
            let code = match *op {
                Op::Floor { .. } => EXT_FLOOR,
                Op::Fract { .. } => EXT_FRACT,
                Op::Exp { .. } => EXT_EXP,
                Op::Exp2 { .. } => EXT_EXP2,
                Op::Log { .. } => EXT_LOG,
                _ => EXT_LOG2,
            };
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::Dot3 { dst, a, b } => {
            emit_op(raw, regs, K_DOT3, 3, dst, 1, a, b, NO_REG)?;
        }
        Op::Reflect3 { dst, i, n } => {
            let mut a = [RVal::Unused; 4];
            let mut b = [RVal::Unused; 4];
            for k in 0..3u16 {
                a[k as usize] = src_of(regs, i.checked_add(k)?)?;
                b[k as usize] = src_of(regs, n.checked_add(k)?)?;
            }
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_REFLECT3,
                    width: 3,
                    dst,
                    lanes: 3,
                    a,
                    b,
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: 0,
                },
            )?;
        }
        Op::Norm3 { dst, src } => {
            emit_op(raw, regs, K_NORM3, 3, dst, 3, src, NO_REG, NO_REG)?;
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => {
            let kind = match op {
                VecBinOp::Add => K_VADD,
                VecBinOp::Sub => K_VSUB,
                VecBinOp::Mul => K_VMUL,
                VecBinOp::Div => K_DIV,
                VecBinOp::Min => K_MIN,
                VecBinOp::Max => K_MAX,
                _ => return None,
            };
            emit_op(raw, regs, kind, count, dst, count, a, b, NO_REG)?;
        }
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => {
            let code = match op {
                VecBinOp::Mul => {
                    emit_op(raw, regs, K_VMULS, count, dst, count, a, s, NO_REG)?;
                    return Some(());
                }
                VecBinOp::Add => EXT_VADDS,
                VecBinOp::Sub => EXT_VSUBS,
                VecBinOp::SubR => EXT_VSUBR,
                VecBinOp::Min => EXT_VMINS,
                VecBinOp::Max => EXT_VMAXS,
                VecBinOp::Div => EXT_VDIVS,
                VecBinOp::DivR => EXT_VDIVR,
                VecBinOp::Step => EXT_VSTEPS,
                VecBinOp::StepR => EXT_VSTEPR,
            };
            emit_op(raw, regs, K_EXT, count, dst, count, a, s, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => {
            let code = match op {
                VecUnOp::Neg => EXT_VNEG,
                VecUnOp::Abs => EXT_VABS,
                VecUnOp::Sqrt => EXT_VSQRT,
                VecUnOp::Floor => EXT_VFLOOR,
                VecUnOp::Fract => EXT_VFRACT,
                VecUnOp::Exp => EXT_VEXP,
                VecUnOp::Exp2 => EXT_VEXP2,
                VecUnOp::Sin => EXT_VSIN,
                VecUnOp::Cos => EXT_VCOS,
            };
            emit_op(raw, regs, K_EXT, count, dst, count, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => {
            emit_op(raw, regs, K_VSELECT, count, dst, count, cond, t, f)?;
        }
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            emit_op(raw, regs, K_VFMSUB_S, count, dst, count, a, s, c)?;
        }
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => {
            emit_op(raw, regs, K_VMIXS, count, dst, count, a, b, t)?;
        }
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => {
            emit_op(raw, regs, K_VCLAMPS, count, dst, count, src, lo, hi)?;
        }
        Op::Smoothstep {
            dst,
            x,
            e0,
            e1,
            count,
            flags,
        } => {
            let fixed_x = flags & 0b100 != 0;
            let fixed_e0 = flags & 0b1 != 0;
            let fixed_e1 = flags & 0b10 != 0;
            let mut av = [RVal::Unused; 4];
            let mut bv = [RVal::Unused; 4];
            let mut cv = [RVal::Unused; 4];
            for k in 0..count as u16 {
                let lane = k as usize;
                av[lane] = if fixed_x {
                    src_of(regs, x)?
                } else {
                    src_of(regs, x.checked_add(k)?)?
                };
                bv[lane] = if fixed_e0 {
                    src_of(regs, e0)?
                } else {
                    src_of(regs, e0.checked_add(k)?)?
                };
                cv[lane] = if fixed_e1 {
                    src_of(regs, e1)?
                } else {
                    src_of(regs, e1.checked_add(k)?)?
                };
            }
            if raw.len() >= MAX_RAW_TAPE_OPS {
                return None;
            }
            for k in 0..u16::from(count) {
                *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Temp(dst + k));
            }
            let kind = if flags & 0b1000 != 0 {
                K_SMOOTHSTEP_PRE
            } else {
                K_SMOOTHSTEP
            };
            raw.push(RawOp {
                kind,
                width: count,
                dst,
                lanes: count,
                a: av,
                b: bv,
                c: cv,
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            });
        }
        Op::LoadBuiltin { dst, id } => {
            let code = match id {
                builtin_id::FRAG_COORD_X => EXT_FRAG_X,
                builtin_id::FRAG_COORD_Y => EXT_FRAG_Y,
                _ => return None,
            };
            emit_op(raw, regs, K_EXT, 1, dst, 1, NO_REG, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::Sin { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_SIN;
            }
        }
        Op::SinCos {
            dst_sin,
            dst_cos,
            src,
        } => {
            let value = src_of(regs, src)?;
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_SINCOS,
                    width: 1,
                    dst: dst_sin,
                    lanes: 1,
                    a: [value, RVal::Unused, RVal::Unused, RVal::Unused],
                    b: [RVal::Unused; 4],
                    c: [RVal::Unused; 4],
                    d: [
                        RVal::Temp(dst_cos),
                        RVal::Unused,
                        RVal::Unused,
                        RVal::Unused,
                    ],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: 0,
                },
            )?;
        }
        Op::Cos { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_COS;
            }
        }
        Op::Abs { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_ABS;
            }
        }
        Op::DfDx { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_DFDX;
            }
        }
        Op::DfDy { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_DFDY;
            }
        }
        Op::Fwidth { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_FWIDTH;
            }
        }
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => {
            emit_op(raw, regs, K_VFMADD, count, dst, count, a, b, c)?;
        }
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            emit_op(raw, regs, K_VFMADDS, count, dst, count, a, s, c)?;
        }
        Op::Sample2D { dst, sampler, u, v } => {
            *samples = samples.saturating_add(1);
            emit_op(raw, regs, K_SAMPLE2D, 4, dst, 4, u, v, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = sampler;
            }
        }
        Op::Sample2DLod {
            dst,
            sampler,
            u,
            v,
            lod,
        } => {
            *samples = samples.saturating_add(1);
            let a = [
                src_of(regs, u)?,
                src_of(regs, v)?,
                src_of(regs, lod)?,
                RVal::Unused,
            ];
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_SAMPLE2D_LOD,
                    width: 3,
                    dst,
                    lanes: 4,
                    a,
                    b: [RVal::Unused; 4],
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: sampler,
                },
            )?;
        }
        Op::SampleCube {
            dst,
            sampler,
            x,
            y,
            z,
        } => {
            *samples = samples.saturating_add(1);
            let a = [
                src_of(regs, x)?,
                src_of(regs, y)?,
                src_of(regs, z)?,
                RVal::Unused,
            ];
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_SAMPLE_CUBE,
                    width: 3,
                    dst,
                    lanes: 4,
                    a,
                    b: [RVal::Unused; 4],
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: sampler,
                },
            )?;
        }
        Op::SampleCubeLod {
            dst,
            sampler,
            dir,
            lod,
        } => {
            *samples = samples.saturating_add(1);
            let a = [
                src_of(regs, dir)?,
                src_of(regs, dir.checked_add(1)?)?,
                src_of(regs, dir.checked_add(2)?)?,
                src_of(regs, lod)?,
            ];
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_SAMPLE_CUBE_LOD,
                    width: 4,
                    dst,
                    lanes: 4,
                    a,
                    b: [RVal::Unused; 4],
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: sampler,
                },
            )?;
        }
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => {
            *samples = samples.saturating_add(1);
            let a = [
                src_of(regs, u)?,
                src_of(regs, v)?,
                src_of(regs, ref_z)?,
                RVal::Unused,
            ];
            push_custom(
                raw,
                regs,
                RawOp {
                    kind: R_SAMPLE2D_SHADOW,
                    width: 3,
                    dst,
                    lanes: 1,
                    a,
                    b: [RVal::Unused; 4],
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: sampler,
                },
            )?;
        }
        _ => return None,
    }
    Some(())
}

/// Rewrites setup operands through `map` and gives each setup output a fresh register id, so
/// body writes cannot alias it and setup ops can be scheduled just before their first use.
fn rename_setup_outputs(
    setup: &mut [RawOp],
    regs: &mut [Option<RVal>],
    num_regs: &mut usize,
) -> Option<()> {
    let base_regs = regs.len();
    let mut map = vec![u16::MAX; base_regs];
    for op in setup.iter_mut() {
        let ol = operand_lanes(op.kind(), op.width);
        for (vals, n) in [
            (&mut op.a, ol[0]),
            (&mut op.b, ol[1]),
            (&mut op.c, ol[2]),
            (&mut op.d, ol[3]),
        ] {
            for v in vals.iter_mut().take(n as usize) {
                remap_setup_val(v, &map);
            }
        }
        remap_setup_val(&mut op.du, &map);
        remap_setup_val(&mut op.dv, &map);
        let lanes = usize::from(op.lanes);
        if lanes != 0 {
            let fresh = *num_regs;
            let end = fresh.checked_add(lanes)?;
            if end > usize::from(u16::MAX) + 1 {
                return None;
            }
            let fresh16 = u16::try_from(fresh).ok()?;
            let dst = usize::from(op.dst);
            if dst.checked_add(lanes)? > map.len() {
                return None;
            }
            for k in 0..lanes {
                map[dst + k] = fresh16 + k as u16;
            }
            op.dst = fresh16;
            *num_regs = end;
        }
        if let Some(dst2) = op_dst2(op) {
            let fresh = *num_regs;
            let end = fresh.checked_add(1)?;
            if end > usize::from(u16::MAX) + 1 {
                return None;
            }
            let fresh16 = u16::try_from(fresh).ok()?;
            let slot = map.get_mut(usize::from(dst2))?;
            *slot = fresh16;
            op.d[0] = RVal::Temp(fresh16);
            *num_regs = end;
        }
    }
    for slot in regs.iter_mut() {
        if let Some(RVal::Temp(r)) = *slot {
            if let Some(&fresh) = map.get(r as usize) {
                if fresh != u16::MAX {
                    *slot = Some(RVal::Temp(fresh));
                }
            }
        }
    }
    Some(())
}

fn remap_setup_val(v: &mut RVal, map: &[u16]) {
    if let RVal::Temp(r) = *v {
        if let Some(&fresh) = map.get(r as usize) {
            if fresh != u16::MAX {
                *v = RVal::Temp(fresh);
            }
        }
    }
}

fn note_setup_use(reg: u16, base_regs: usize, owner: &[usize], anchor: &mut [usize], at: usize) {
    let Some(&i) = (reg as usize)
        .checked_sub(base_regs)
        .and_then(|x| owner.get(x))
    else {
        return;
    };
    if i < anchor.len() && at < anchor[i] {
        anchor[i] = at;
    }
}

/// Schedules setup ops just before the body op that first needs them, shrinking their live
/// ranges so a 23-tap blur fits the fixed 32-temp tape file.
fn interleave_setup_ops(
    setup: Vec<RawOp>,
    body: Vec<RawOp>,
    out_vals: &[RVal; 4],
    base_regs: usize,
    num_regs: usize,
) -> Vec<RawOp> {
    if setup.is_empty() {
        return body;
    }
    let span = num_regs.saturating_sub(base_regs);
    let mut owner = vec![usize::MAX; span];
    for (i, op) in setup.iter().enumerate() {
        let dst = op.dst() as usize;
        for k in 0..usize::from(op.lanes) {
            let r = dst + k;
            if let Some(slot) = r.checked_sub(base_regs).and_then(|x| owner.get_mut(x)) {
                *slot = i;
            }
        }
        if let Some(dst2) = op_dst2(op) {
            let r = usize::from(dst2);
            if let Some(slot) = r.checked_sub(base_regs).and_then(|x| owner.get_mut(x)) {
                *slot = i;
            }
        }
    }
    let mut anchor = vec![usize::MAX; setup.len()];
    let mut reads = [0u16; 16];
    for (j, op) in body.iter().enumerate() {
        let n = raw_reads(op, &mut reads);
        for &r in &reads[..n] {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, j);
            }
        }
    }
    for v in out_vals {
        if let RVal::Temp(r) = *v {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, body.len());
            }
        }
    }
    for i in (0..setup.len()).rev() {
        let at = anchor[i];
        if at == usize::MAX {
            continue;
        }
        let n = raw_reads(&setup[i], &mut reads);
        for &r in &reads[..n] {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, at);
            }
        }
    }
    let mut out = Vec::with_capacity(setup.len() + body.len());
    for j in 0..=body.len() {
        for (i, op) in setup.iter().enumerate() {
            if anchor[i] == j {
                out.push(*op);
            }
        }
        if j < body.len() {
            out.push(body[j]);
        }
    }
    out
}

fn each_operand_mut(op: &mut RawOp, mut f: impl FnMut(&mut RVal)) {
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, n) in [
        (&mut op.a, ol[0]),
        (&mut op.b, ol[1]),
        (&mut op.c, ol[2]),
        (&mut op.d, ol[3]),
    ] {
        for v in vals.iter_mut().take(n as usize) {
            f(v);
        }
    }
    f(&mut op.du);
    f(&mut op.dv);
}

fn visit_operands(op: &RawOp, mut f: impl FnMut(RVal)) {
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, n) in [
        (op.a(), ol[0]),
        (op.b(), ol[1]),
        (op.c(), ol[2]),
        (op.d, ol[3]),
    ] {
        for &v in vals.iter().take(n as usize) {
            f(v);
        }
    }
    f(op.du);
    f(op.dv);
}

/// Highest uniform index past the six-bit operand field in `raw`/`out_vals`; `0` when none.
/// Returns `None` when an index falls past the 14-bit `K_LOAD` base range.
fn high_uniform_limit(raw: &[RawOp], out_vals: &[RVal; 4]) -> Option<u16> {
    let mut max = 0u16;
    let mut note = |v: RVal| -> Option<()> {
        let RVal::Uniform(idx) = v else {
            return Some(());
        };
        if idx < 64 {
            return Some(());
        }
        if usize::from(idx) >= KLOAD_UNIFORM_LIMIT {
            return None;
        }
        max = max.max(idx);
        Some(())
    };
    for op in raw {
        let ol = operand_lanes(op.kind(), op.width);
        let runs = [op.a(), op.b(), op.c(), op.d];
        for (vals, lanes) in runs.iter().zip(ol) {
            for &v in &vals[..usize::from(lanes)] {
                note(v)?;
            }
        }
        note(op.du)?;
        note(op.dv)?;
    }
    for &v in out_vals.iter() {
        note(v)?;
    }
    Some(max)
}

/// Builds a raw `K_LOAD` op reading the contiguous uniform run `start..start + len`.
fn kload_raw(start: u16, len: u8, dst: u16) -> RawOp {
    let mut a = [RVal::Unused; 4];
    for (k, slot) in a.iter_mut().enumerate().take(usize::from(len)) {
        *slot = RVal::Uniform(start + k as u16);
    }
    RawOp {
        kind: K_LOAD,
        width: len,
        dst,
        lanes: len,
        a,
        b: [RVal::Unused; 4],
        c: [RVal::Unused; 4],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    }
}

/// Moves high uniforms into fresh temporaries loaded by one `K_LOAD` per contiguous run at
/// the run's first use, so `K_LOAD`'s 14-bit `a`/`c` base reaches every `std140` slot.
fn remap_high_uniforms_hoist(
    raw: &mut Vec<RawOp>,
    out_vals: &mut [RVal; 4],
    num_regs: &mut usize,
) -> Option<()> {
    let mut highs: Vec<u16> = Vec::new();
    for op in raw.iter() {
        visit_operands(op, |v| {
            let RVal::Uniform(idx) = v else { return };
            if idx >= 64 {
                highs.push(idx);
            }
        });
    }
    for v in out_vals.iter() {
        let RVal::Uniform(idx) = *v else { continue };
        if idx >= 64 {
            highs.push(idx);
        }
    }
    if highs.is_empty() {
        return Some(());
    }
    highs.sort_unstable();
    highs.dedup();
    if usize::from(*highs.last()?) >= KLOAD_UNIFORM_LIMIT {
        return None;
    }
    let mut groups: Vec<(u16, u8, u16)> = Vec::new();
    let mut i = 0usize;
    while i < highs.len() {
        let start = highs[i];
        let mut len = 1usize;
        while i + len < highs.len() && len < 4 && highs[i + len] == start + len as u16 {
            len += 1;
        }
        let fresh = *num_regs;
        let end = fresh.checked_add(len)?;
        if end > usize::from(u16::MAX) + 1 {
            return None;
        }
        let fresh16 = u16::try_from(fresh).ok()?;
        groups.push((start, len as u8, fresh16));
        *num_regs = end;
        i += len;
    }
    let first_use = raw.len();
    let mut uses = vec![first_use; groups.len()];
    let find = |idx: u16| -> Option<usize> {
        let pos = groups.partition_point(|&(start, _, _)| start <= idx);
        if pos == 0 {
            return None;
        }
        let (start, len, _) = groups[pos - 1];
        (idx >= start && idx < start + u16::from(len)).then_some(pos - 1)
    };
    for (i, op) in raw.iter_mut().enumerate() {
        each_operand_mut(op, |v| {
            let RVal::Uniform(idx) = *v else { return };
            if idx < 64 {
                return;
            }
            let Some(g) = find(idx) else { return };
            let (start, _, reg) = groups[g];
            *v = RVal::Temp(reg + (idx - start));
            uses[g] = uses[g].min(i);
        });
    }
    for v in out_vals.iter_mut() {
        let RVal::Uniform(idx) = *v else { continue };
        if idx < 64 {
            continue;
        }
        let Some(g) = find(idx) else { continue };
        let (start, _, reg) = groups[g];
        *v = RVal::Temp(reg + (idx - start));
        uses[g] = uses[g].min(first_use);
    }
    let mut merged = Vec::with_capacity(raw.len() + groups.len());
    for (i, &op) in raw.iter().enumerate() {
        for (g, &(start, len, reg)) in groups.iter().enumerate() {
            if uses[g] == i {
                merged.push(kload_raw(start, len, reg));
            }
        }
        merged.push(op);
    }
    for (g, &(start, len, reg)) in groups.iter().enumerate() {
        if uses[g] == first_use {
            merged.push(kload_raw(start, len, reg));
        }
    }
    *raw = merged;
    Some(())
}

/// Replaces each high-uniform run in `vals` with a fresh temporary loaded before its op.
fn replace_operand_reload(
    vals: &mut [RVal; 4],
    lanes: u8,
    loads: &mut Vec<RawOp>,
    num_regs: &mut usize,
) -> Option<()> {
    let n = usize::from(lanes).min(vals.len());
    let mut k = 0usize;
    while k < n {
        let RVal::Uniform(idx) = vals[k] else {
            k += 1;
            continue;
        };
        if idx < 64 {
            k += 1;
            continue;
        }
        if usize::from(idx) >= KLOAD_UNIFORM_LIMIT {
            return None;
        }
        let mut len = 1usize;
        while k + len < n {
            let Some(next) = idx.checked_add(len as u16) else {
                break;
            };
            if vals[k + len] != RVal::Uniform(next) {
                break;
            }
            len += 1;
        }
        if usize::from(idx) + len > KLOAD_UNIFORM_LIMIT {
            return None;
        }
        let fresh = *num_regs;
        let end = fresh.checked_add(len)?;
        if end > usize::from(u16::MAX) + 1 {
            return None;
        }
        let fresh16 = u16::try_from(fresh).ok()?;
        for j in 0..len {
            vals[k + j] = RVal::Temp(fresh16 + j as u16);
        }
        loads.push(kload_raw(idx, len as u8, fresh16));
        *num_regs = end;
        k += len;
    }
    Some(())
}

/// Reloads one scalar operand lane as a fresh temporary loaded just before its op.
fn replace_scalar_reload(
    lane: &mut RVal,
    loads: &mut Vec<RawOp>,
    num_regs: &mut usize,
) -> Option<()> {
    let mut vals = [*lane, RVal::Unused, RVal::Unused, RVal::Unused];
    replace_operand_reload(&mut vals, 1, loads, num_regs)?;
    *lane = vals[0];
    Some(())
}

/// Reloads high uniforms into short-lived temporaries just before each use, trading extra
/// `K_LOAD` ops for zero long-lived uniform temporaries when hoisting would exhaust the file.
fn remap_high_uniforms_reload(
    raw: &mut Vec<RawOp>,
    out_vals: &mut [RVal; 4],
    num_regs: &mut usize,
) -> Option<()> {
    let mut merged = Vec::with_capacity(raw.len() + 8);
    for op in raw.iter() {
        let mut op = *op;
        let ol = operand_lanes(op.kind(), op.width);
        let mut loads = Vec::new();
        replace_operand_reload(&mut op.a, ol[0], &mut loads, num_regs)?;
        replace_operand_reload(&mut op.b, ol[1], &mut loads, num_regs)?;
        replace_operand_reload(&mut op.c, ol[2], &mut loads, num_regs)?;
        replace_operand_reload(&mut op.d, ol[3], &mut loads, num_regs)?;
        replace_scalar_reload(&mut op.du, &mut loads, num_regs)?;
        replace_scalar_reload(&mut op.dv, &mut loads, num_regs)?;
        merged.extend(loads);
        merged.push(op);
    }
    let mut tail = Vec::new();
    for v in out_vals.iter_mut() {
        replace_scalar_reload(v, &mut tail, num_regs)?;
    }
    merged.extend(tail);
    *raw = merged;
    Some(())
}

/// Recognizes a straight-line fragment body as a native micro tape. Anything the tape cannot
/// reproduce exactly returns `None`, so the VM keeps the shader.
pub(super) fn recognize_tape(fs: &CompiledShader, allow_discard: bool) -> Option<NativeFragKernel> {
    let (ret, body) = match fs.ops.split_last() {
        Some((Op::ReturnVec4 { src }, body)) => (*src, body),
        _ => return None,
    };
    let mut consts = [0.0f32; MAX_TAPE_CONSTS];
    let mut next_const = 0u8;
    let mut regs: Vec<Option<RVal>> = vec![None; fs.num_regs];
    // Sorted register ids keep runs of adjacent literal registers adjacent in the window.
    let mut inits: Vec<(u16, f32)> = fs.const_inits.clone();
    inits.sort_by_key(|&(r, _)| r);
    for (r, value) in inits {
        let slot = alloc_const(&mut consts, &mut next_const, value)?;
        *regs.get_mut(r as usize)? = Some(RVal::Const(slot));
    }
    for &(r, idx) in &fs.uniform_inits {
        *regs.get_mut(r as usize)? = Some(RVal::Uniform(idx));
    }
    let mut setup_raw: Vec<RawOp> = Vec::new();
    let mut samples = 0u8;
    let mut discards = 0u8;
    for op in &fs.setup_ops {
        if is_control(op) {
            return None;
        }
        emit_ir_op(
            op,
            fs,
            &mut regs,
            &mut setup_raw,
            &mut consts,
            &mut next_const,
            &mut samples,
        )?;
    }
    let mut num_regs = fs.num_regs;
    rename_setup_outputs(&mut setup_raw, &mut regs, &mut num_regs)?;
    let mut raw: Vec<RawOp> = Vec::new();
    let mut pc = 0usize;
    while pc < body.len() {
        let op = &body[pc];
        if allow_discard && matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. }) {
            let is_discard = matches!(body.get(pc + 1), Some(Op::Discard))
                && matches!(body.get(pc + 2), Some(Op::MaskPop));
            if !is_discard {
                return None;
            }
            match *op {
                Op::MaskPush { cond, skip } if skip as usize == pc + 2 => {
                    emit_op(
                        &mut raw,
                        &mut regs,
                        K_DISCARD_IF,
                        1,
                        0,
                        0,
                        cond,
                        NO_REG,
                        NO_REG,
                    )?;
                }
                Op::IfCmp {
                    op: cmp,
                    a,
                    b,
                    skip,
                } if skip as usize == pc + 2 => {
                    emit_op(&mut raw, &mut regs, K_DISCARD_CMP, 1, 0, 0, a, b, NO_REG)?;
                    if let Some(last) = raw.last_mut() {
                        last.imm = cmp as u8;
                    }
                }
                _ => return None,
            }
            discards += 1;
            pc += 3;
            continue;
        }
        if is_control(op) {
            return None;
        }
        emit_ir_op(
            op,
            fs,
            &mut regs,
            &mut raw,
            &mut consts,
            &mut next_const,
            &mut samples,
        )?;
        pc += 1;
    }
    if samples > MAX_TAPE_SAMPLES {
        return None;
    }
    if setup_raw.len() + raw.len() > MAX_RAW_TAPE_OPS {
        return None;
    }
    let mut out_vals = [RVal::Unused; 4];
    for (ch, slot) in out_vals.iter_mut().enumerate() {
        *slot = src_of(&regs, ret.wrapping_add(ch as u16))?;
    }
    let body_len = raw.len();
    let mut raw = interleave_setup_ops(setup_raw, raw, &out_vals, fs.num_regs, num_regs);
    let live_setup = raw.len() - body_len;
    // The VM runs setup ops once per draw; a tape re-runs every live setup op per batch.
    // Reject tapes whose setup work is a large share of the body (e.g. uniform-heavy UBOs).
    if live_setup >= MIN_LIVE_SETUP_OPS
        && body_len >= MIN_SETUP_BODY_OPS
        && live_setup * SETUP_BODY_DIVISOR >= body_len
    {
        return None;
    }
    fuse_sample2d(&mut raw, &out_vals);
    fuse_uv_offsets(&mut raw, &out_vals);
    fuse_lit_ops(&mut raw, &out_vals);
    fuse_clamp_ops(&mut raw, &out_vals);
    fuse_chain_ops(&mut raw, &out_vals, &consts);
    fuse_sin_ops(&mut raw, &out_vals);
    let high_uniform = high_uniform_limit(&raw, &out_vals)?;
    let base_raw = if high_uniform == 0 {
        Vec::new()
    } else {
        raw.clone()
    };
    let base_out = out_vals;
    let base_regs = num_regs;
    // Hoist high uniforms into first-use temporaries first; fall back to per-use reloads when
    // hoisted temporaries would overflow the temp file or the tape op budget.
    let attempts = if high_uniform == 0 { 1 } else { 2 };
    for attempt in 0..attempts {
        let reload = attempt == 1;
        if reload {
            raw = base_raw.clone();
            out_vals = base_out;
            num_regs = base_regs;
        }
        if high_uniform != 0 {
            let remapped = if reload {
                remap_high_uniforms_reload(&mut raw, &mut out_vals, &mut num_regs)
            } else {
                remap_high_uniforms_hoist(&mut raw, &mut out_vals, &mut num_regs)
            };
            if remapped.is_none() {
                continue;
            }
        }
        if raw.len() > MAX_TAPE_OPS {
            continue;
        }
        let mut tape = MicroTape {
            ops: [MicroOp::NONE; MAX_TAPE_OPS],
            len: 0,
            consts,
            inputs: 0,
            uniforms: 0,
            discard: false,
            num_temps: 1,
            flags: 0,
            out: [0; 4],
            uv_deltas: [0; MAX_UV_DELTAS],
            uv_delta_count: 0,
            uv_ops: [0; MAX_TAPE_SAMPLES as usize],
        };
        if encode_tape(&raw, num_regs, out_vals, samples, &mut tape).is_none() {
            continue;
        }
        tape.discard = discards > 0;
        return Some(NativeFragKernel::Micro(tape));
    }
    None
}
