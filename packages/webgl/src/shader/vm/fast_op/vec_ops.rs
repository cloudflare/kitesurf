// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    bit_bin_lanes, exec_binary_transcendental, exec_rare_math, exec_sincos,
    exec_unary_transcendental, exec_vec_op, exec_vec_un_math, mask_from_nonzero, Ctx, FastRegs,
    RegFile, FAST_REG_CAP,
};
use super::chains::exec_vec_op_slow;
use super::math_ops::dot3;
use super::{FastOp, Tag};
use crate::math::Lane16;
use crate::shader::ir::{IntBinOp, IntUnOp, Op, VecBinOp, VecUnOp};

/// Expands `body` per lane of a `count`-lane window, falling back to the shared wide body when
/// the count exceeds four lanes.
macro_rules! vec_direct {
    ($regs:expr, $count:expr, $active:expr, $op:expr, $all_active:expr, |$i:ident| $body:block) => {
        unroll4!($count, |$i| $body, {
            exec_vec_op_fast($regs.as_mut_slice(), $active, $op, $all_active);
        });
    };
}

/// Unrolled `VecBin` lane loop for one lane method over the two operand windows, then returns;
/// counts above four keep the wide body.
macro_rules! bin_lane_loop {
    ($regs:expr, $op:expr, $count:expr, $method:ident) => {
        if $count <= 4 {
            unroll4!(
                $count,
                |i| {
                    let b = $regs.rd($op.rb() + i);
                    let c = $regs.rd($op.rc() + i);
                    $regs.wr($op.ra() + i, b.$method(c));
                },
                {}
            );
            return;
        }
    };
}

/// Unrolled `VecBinS` lane loop for one lane method over the source window and the scalar
/// loaded once, then returns; counts above four keep the wide body.
macro_rules! bin_s_lane_loop {
    ($regs:expr, $count:expr, $dst:expr, $src:expr, $s:expr, $method:ident) => {
        if $count <= 4 {
            unroll4!(
                $count,
                |i| {
                    let v = $regs.rd($src + i).$method($s);
                    $regs.wr($dst + i, v);
                },
                {}
            );
            return;
        }
    };
}

/// Rebuilds the wide vector op for the packed forms that share `exec_vec_op`: the `StepR`/`DivR`
/// elementwise forms, the masked `fmadd` scalar, and the fallback when a count exceeds four.
#[inline(never)]
pub(super) fn exec_vec_op_fast(regs: &mut [Lane16], active: &Lane16, op: FastOp, all_active: bool) {
    let (a, b, c, d) = (op.ra(), op.rb(), op.rc(), op.rd());
    let original = match op.tag() {
        Tag::VecMaskedFmaddS => Op::VecMaskedFmaddS {
            count: op.e(),
            dst: a,
            a: b,
            s: c,
            c: d,
        },
        Tag::VecMaskedMov => Op::VecMaskedMov {
            count: op.d(),
            dst: a,
            src: b,
        },
        Tag::VecMov => Op::VecMov {
            count: op.d(),
            dst: a,
            src: b,
        },
        Tag::VecBinS => Op::VecBinS {
            op: bin_from(op.re()),
            count: op.d(),
            dst: a,
            a: b,
            s: c,
        },
        Tag::VecBin => Op::VecBin {
            op: bin_from(op.re()),
            count: op.d(),
            dst: a,
            a: b,
            b: c,
        },
        Tag::VecFmaddS => Op::VecFmaddS {
            count: op.e(),
            dst: a,
            a: b,
            s: c,
            c: d,
        },
        Tag::VecFmsubS => Op::VecFmsubS {
            count: op.e(),
            dst: a,
            a: b,
            s: c,
            c: d,
        },
        Tag::VecFmadd => Op::VecFmadd {
            count: op.e(),
            dst: a,
            a: b,
            b: c,
            c: d,
        },
        Tag::VecSelect => Op::VecSelect {
            count: op.e(),
            dst: a,
            cond: b,
            t: c,
            f: d,
        },
        Tag::VecUn => Op::VecUn {
            op: un_from(op.re()),
            count: op.d(),
            dst: a,
            src: b,
        },
        Tag::VecMixS => Op::VecMixS {
            dst: a,
            a: b,
            b: c,
            t: d,
            count: op.e(),
        },
        Tag::VecClampS => Op::VecClampS {
            dst: a,
            src: b,
            lo: c,
            hi: d,
            count: op.e(),
        },
        _ => Op::VecBin {
            op: bin_from(op.re()),
            count: op.d(),
            dst: a,
            a: b,
            b: c,
        },
    };
    exec_vec_op(regs, original, active, all_active);
}

/// `VecMaskedFmaddS` direct path for counts up to four: one fused multiply-add per register
/// with the active mask applied in place. Partial overlapping windows, `s` inside the window
/// and counts above four keep the shared wide body.
#[inline(never)]
pub(super) fn exec_vec_masked_fmadd_s_fast(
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

/// Packed `IntBinOp` bytes in opcode order; the last entry also covers a future opcode.
const INT_BIN_OPS: [IntBinOp; 21] = [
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
];

/// Packed `IntUnOp` bytes in opcode order; the last entry also covers a future opcode.
const INT_UN_OPS: [IntUnOp; 10] = [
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
];

/// Packed `VecBinOp` bytes in opcode order; the last entry also covers a future opcode.
const VEC_BIN_OPS: [VecBinOp; 10] = [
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
];

/// Packed `VecUnOp` bytes in opcode order; the last entry also covers a future opcode.
const VEC_UN_OPS: [VecUnOp; 9] = [
    VecUnOp::Neg,
    VecUnOp::Abs,
    VecUnOp::Sqrt,
    VecUnOp::Floor,
    VecUnOp::Fract,
    VecUnOp::Exp,
    VecUnOp::Exp2,
    VecUnOp::Sin,
    VecUnOp::Cos,
];

/// A packed `IntBinOp` byte back to its opcode.
#[inline(always)]
pub(super) fn int_bin_from(v: u8) -> IntBinOp {
    let ops = &INT_BIN_OPS;
    ops.get(usize::from(v)).copied().unwrap_or(IntBinOp::GeU)
}

/// A packed `IntUnOp` byte back to its opcode.
#[inline(always)]
pub(super) fn int_un_from(v: u8) -> IntUnOp {
    let ops = &INT_UN_OPS;
    ops.get(usize::from(v))
        .copied()
        .unwrap_or(IntUnOp::BoolToInt)
}

/// A packed `VecBinOp` byte back to its opcode.
#[inline(always)]
pub(super) fn bin_from(v: u16) -> VecBinOp {
    let ops = &VEC_BIN_OPS;
    ops.get(usize::from(v)).copied().unwrap_or(VecBinOp::DivR)
}

/// A packed `VecUnOp` byte back to its opcode.
#[inline(always)]
pub(super) fn un_from(v: u16) -> VecUnOp {
    let ops = &VEC_UN_OPS;
    ops.get(usize::from(v)).copied().unwrap_or(VecUnOp::Cos)
}

/// Fused consecutive `pow`s over one source window: shares the active mask and one uniform
/// positive exponent check across the whole window, calling the 4-quad helper per register.
#[inline(never)]
pub(super) fn exec_pow_vec_fast(regs: &mut [Lane16; FAST_REG_CAP], active: &Lane16, op: FastOp) {
    let count = op.e();
    if count == 0 {
        return;
    }
    let (dst, src, exp) = (op.ra(), op.rb(), op.rc());
    let exp_lane = regs[usize::from(op.c())];
    let uniform = super::super::scalar::uniform_positive_lane16(exp_lane);
    let mut regs = FastRegs(regs);
    if let Some(y) = uniform {
        let all_live = active.0.iter().all(|q| q.mask_any());
        for k in 0..u16::from(count) {
            let (d, s) = (dst + k, src + k);
            if all_live {
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                {
                    super::super::scalar::exec_pow_log2_4quads(&mut regs, d, s, y);
                    super::super::scalar::exec_pow_exp2_4quads(&mut regs, d, y);
                }
                #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                {
                    super::super::scalar::exec_pow_4quads_uniform(&mut regs, d, s, y, active);
                }
            } else {
                super::super::scalar::exec_pow_4quads_uniform(&mut regs, d, s, y, active);
            }
        }
    } else {
        for k in 0..u16::from(count) {
            super::super::scalar::exec_pow_4quads(&mut regs, dst + k, src + k, exp, active);
        }
    }
}

/// Unary, binary and paired transcendentals on the fixed register file: direct array borrows
/// avoid `SliceRegs` Option checks and the shadow frame on the hottest math path.
#[inline(never)]
pub(super) fn exec_transcendental_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    binary: bool,
) {
    if binary && op.e() != 0 {
        exec_pow_vec_fast(regs, active, op);
        return;
    }
    let mut regs = FastRegs(regs);
    if binary {
        exec_binary_transcendental(&mut regs, op.ra(), op.rb(), op.rc(), op.d() == 0, active);
        return;
    }
    match op.tag() {
        Tag::UnaryMath => match op.c() {
            0 => super::super::exec_unary_sin(&mut regs, op.ra(), op.rb(), active),
            1 => super::super::exec_unary_cos(&mut regs, op.ra(), op.rb(), active),
            code => exec_unary_transcendental(&mut regs, code, op.ra(), op.rb(), active),
        },
        Tag::SinCos => exec_sincos(&mut regs, op.ra(), op.rb(), op.rc(), active),
        _ => {}
    }
}

/// Integer bitwise ALU over raw 32-bit lane words on the fixed register file, kept outlined
/// so `run` carries no bitwise or shift body.
#[inline(never)]
pub(super) fn exec_bitwise_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let a = regs.rd(op.rb());
    let b = regs.rd(op.rc());
    let v = match op.d() {
        0 => a.bit_and_raw(b),
        1 => a.bit_or_raw(b),
        2 => a.bit_xor_raw(b),
        3 => a.i32_shl_raw(b),
        4 => a.i32_shr_raw(b),
        5 => a.u32_shr_raw(b),
        other => bit_bin_lanes(other, a, b),
    };
    regs.wr(op.ra(), v);
}

/// Raw 32-bit integer ALU and conversions on the fixed register file, outlined so `run` carries
/// no integer or conversion body. The opcode is matched once over all four quads.
#[inline(never)]
pub(super) fn exec_int_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let a = regs.rd(op.rb());
    let v = if op.tag() == Tag::IntBin {
        let b = regs.rd(op.rc());
        macro_rules! quad_bin {
            ($method:ident) => {
                Lane16([
                    a.0[0].$method(b.0[0]),
                    a.0[1].$method(b.0[1]),
                    a.0[2].$method(b.0[2]),
                    a.0[3].$method(b.0[3]),
                ])
            };
        }
        match int_bin_from(op.d()) {
            IntBinOp::Add => quad_bin!(i32_add),
            IntBinOp::Sub => quad_bin!(i32_sub),
            IntBinOp::Mul => quad_bin!(i32_mul),
            IntBinOp::MinS => quad_bin!(i32_min),
            IntBinOp::MaxS => quad_bin!(i32_max),
            IntBinOp::MinU => quad_bin!(u32_min),
            IntBinOp::MaxU => quad_bin!(u32_max),
            IntBinOp::Eq => quad_bin!(i32_eq),
            IntBinOp::Ne => quad_bin!(i32_ne),
            IntBinOp::LtS => quad_bin!(i32_lt),
            IntBinOp::LeS => quad_bin!(i32_le),
            IntBinOp::GtS => quad_bin!(i32_gt),
            IntBinOp::GeS => quad_bin!(i32_ge),
            IntBinOp::LtU => quad_bin!(u32_lt),
            IntBinOp::LeU => quad_bin!(u32_le),
            IntBinOp::GtU => quad_bin!(u32_gt),
            IntBinOp::GeU => quad_bin!(u32_ge),
            other => exec_int_div_cold(other, a, b),
        }
    } else {
        macro_rules! quad_un {
            ($method:ident) => {
                Lane16([
                    a.0[0].$method(),
                    a.0[1].$method(),
                    a.0[2].$method(),
                    a.0[3].$method(),
                ])
            };
        }
        match int_un_from(op.c()) {
            IntUnOp::Neg => quad_un!(i32_neg),
            IntUnOp::AbsS => quad_un!(i32_abs),
            IntUnOp::SignS => quad_un!(i32_sign),
            IntUnOp::BitNot => quad_un!(bit_not_raw),
            IntUnOp::IntToFloat => quad_un!(i32_to_f32),
            IntUnOp::UintToFloat => quad_un!(u32_to_f32),
            IntUnOp::FloatToInt => quad_un!(f32_to_i32),
            IntUnOp::FloatToUint => quad_un!(f32_to_u32),
            IntUnOp::IntToBool => quad_un!(i32_to_bool),
            IntUnOp::BoolToInt => quad_un!(bool_to_i32),
        }
    };
    regs.wr(op.ra(), v);
}

/// Rare integer division and remainder ops, kept outlined so `exec_int_fast` stays small.
#[cold]
#[inline(never)]
fn exec_int_div_cold(op: IntBinOp, a: Lane16, b: Lane16) -> Lane16 {
    macro_rules! quad_bin {
        ($method:ident) => {
            Lane16([
                a.0[0].$method(b.0[0]),
                a.0[1].$method(b.0[1]),
                a.0[2].$method(b.0[2]),
                a.0[3].$method(b.0[3]),
            ])
        };
    }
    match op {
        IntBinOp::DivS => quad_bin!(i32_div),
        IntBinOp::DivU => quad_bin!(u32_div),
        IntBinOp::RemS => quad_bin!(i32_rem),
        IntBinOp::RemU => quad_bin!(u32_rem),
        // `exec_int_fast` only routes the four div/rem ops here.
        _ => a,
    }
}

/// Rare math. Kept outlined so `run` carries no rare body.
#[inline(never)]
pub(super) fn exec_math_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    slow_ops: &[Op],
    op: FastOp,
) {
    match op.tag() {
        Tag::RareMath => {
            if let Some(&original) = slow_ops.get(op.imm() as usize) {
                exec_rare_math(&mut regs[..], original, ctx.deriv_scale);
            }
        }
        Tag::Mod | Tag::FloorMod => {
            let (av, bv) = (regs[usize::from(op.b())], regs[usize::from(op.c())]);
            let q = av.div(bv);
            let t = if op.tag() == Tag::Mod {
                q.trunc()
            } else {
                q.floor()
            };
            regs[usize::from(op.a())] = av.sub(bv.mul(t));
        }
        Tag::Trunc => {
            regs[usize::from(op.a())] = regs[usize::from(op.b())].trunc();
        }
        _ => {}
    }
}

/// `VecBinS` `x * s1` followed by a second scalar op on that product over the same window: one
/// helper keeps the first product in a register instead of storing and reloading it. `kind`
/// selects the tail: 1 subtracts `s2`, 2 adds `s2` and 3 multiplies by `s2`; bit 0x100 of the
/// immediate reverses the subtract or skips the first destination. Fusion only emits these ops
/// with `count <= 4`, so the four unrolled lanes cover every word.
#[inline(always)]
fn vec_bin_s_chain(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp, kind: u8) {
    let mut regs = FastRegs(regs);
    let count = op.imm() as u8;
    let flag = op.imm() & 0x100 != 0;
    let s1 = regs.rd(u16::from(op.c()));
    let s2 = regs.rd(u16::from(op.e()));
    let (src, dst1, dst2) = (op.rb(), op.ra(), op.rd());
    unroll4!(
        count,
        |i| {
            let t = regs.rd(src + i).mul(s1);
            if kind != 2 || !flag {
                regs.wr(dst1 + i, t);
            }
            let v = match kind {
                1 if flag => s2.sub(t),
                1 => t.sub(s2),
                2 => t.add(s2),
                _ => t.mul(s2),
            };
            regs.wr(dst2 + i, v);
        },
        {}
    );
}

/// `VecBinS` `x * s1` followed by `x - s2` or `s2 - x` over the same lane window.
#[inline(never)]
pub(super) fn exec_vec_bin_s_mul_sub_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    vec_bin_s_chain(regs, op, 1);
}

/// `VecBinS` `x * s1` followed by `VecBinS` `Add` of `s2`.
#[inline(never)]
pub(super) fn exec_vec_bin_s_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    vec_bin_s_chain(regs, op, 2);
}

/// `VecBinS` `x * s1` followed by another `VecBinS` `Mul` of that result.
#[inline(never)]
pub(super) fn exec_vec_bin_s_mul_mul_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    vec_bin_s_chain(regs, op, 3);
}

/// `VecBin`: the vector-vector lane loop, split from `VecBinS` so each match arm keeps only
/// its own register pressure and the non-scalar loop stays compact.
#[inline(never)]
pub(super) fn exec_vec_bin_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let count = op.rd();
    let code = op.re();
    if code > VecBinOp::DivR as u16 {
        // Unreachable for an encoded program; a future opcode keeps the wide body.
        exec_vec_op_slow(regs.as_mut_slice(), slow_ops, pc, active, all_active);
        return;
    }
    match bin_from(code) {
        VecBinOp::Add => bin_lane_loop!(regs, op, count, add),
        VecBinOp::Sub => bin_lane_loop!(regs, op, count, sub),
        VecBinOp::Mul => bin_lane_loop!(regs, op, count, mul),
        VecBinOp::Div => bin_lane_loop!(regs, op, count, div),
        VecBinOp::Min => bin_lane_loop!(regs, op, count, min),
        VecBinOp::Max => bin_lane_loop!(regs, op, count, max),
        VecBinOp::SubR => {
            if count <= 4 {
                unroll4!(
                    count,
                    |i| {
                        let l = regs.rd(op.rc() + i);
                        let r = regs.rd(op.rb() + i);
                        regs.wr(op.ra() + i, l.sub(r));
                    },
                    {}
                );
                return;
            }
        }
        VecBinOp::Step => {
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
        // `DivR`/`StepR` keep the wide body.
        _ => {}
    }
    exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
}

/// `VecBinS`: the scalar-vector lane loop, unrolled for counts up to four with the scalar
/// loaded once; other counts keep the wide body.
#[inline(never)]
pub(super) fn exec_vec_bin_s_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let count = op.rd();
    let (dst, src, scalar) = (op.ra(), op.rb(), op.rc());
    let s = regs.rd(scalar);
    let code = op.re();
    if code > VecBinOp::DivR as u16 {
        // Unreachable for an encoded program; a future opcode keeps the wide body.
        exec_vec_op_slow(regs.as_mut_slice(), slow_ops, pc, active, all_active);
        return;
    }
    match bin_from(code) {
        VecBinOp::Add => bin_s_lane_loop!(regs, count, dst, src, s, add),
        VecBinOp::Sub => bin_s_lane_loop!(regs, count, dst, src, s, sub),
        VecBinOp::Mul => bin_s_lane_loop!(regs, count, dst, src, s, mul),
        VecBinOp::Div => bin_s_lane_loop!(regs, count, dst, src, s, div),
        VecBinOp::Min => bin_s_lane_loop!(regs, count, dst, src, s, min),
        VecBinOp::Max => bin_s_lane_loop!(regs, count, dst, src, s, max),
        VecBinOp::SubR => {
            if count <= 4 {
                unroll4!(
                    count,
                    |i| {
                        let v = s.sub(regs.rd(src + i));
                        regs.wr(dst + i, v);
                    },
                    {}
                );
                return;
            }
        }
        VecBinOp::Step => {
            if count <= 4 {
                unroll4!(
                    count,
                    |i| {
                        let v = s.ge(regs.rd(src + i)).and(Lane16::splat_f32(1.0));
                        regs.wr(dst + i, v);
                    },
                    {}
                );
                return;
            }
        }
        // `DivR`/`StepR` keep the wide body.
        _ => {}
    }
    exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
}

/// `VecUn`: the per-lane unary loops and per-quad transcendentals, outlined with `VecBin`.
#[inline(never)]
pub(super) fn exec_vec_un_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let (dst, src) = (op.ra(), op.rb());
    macro_rules! un_loop {
        ($method:ident) => {{
            unroll4!(
                op.rd(),
                |i| {
                    let v = regs.rd(src + i).$method();
                    regs.wr(dst + i, v);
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
            exec_vec_un_math(&mut regs, VecUnOp::$op, op.rd() as u8, dst, src, active)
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
pub(super) fn exec_dot3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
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
pub(super) fn exec_sqrt_mul_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let t = regs[usize::from(op.b())].mul(regs[usize::from(op.c())]);
    let b = u16::from(op.imm() as u8);
    let v = regs[usize::from(op.e())].mul_add(regs[usize::from(b)], t);
    regs[usize::from(op.d())] = v;
    regs[usize::from(op.a())] = v.sqrt();
}

/// `VecFmaddS` followed by `VecUn Floor` and `VecUn Fract` over the same destination. Each pass
/// covers all lanes before the next starts, preserving the sequential op order on overlapping
/// register ranges.
#[inline(never)]
pub(super) fn exec_vec_fmadd_floor_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = (op.imm() >> 8) as u8;
    let (dst, a, c) = (op.ra(), op.rb(), op.rd());
    let s = regs.rd(op.rc());
    let fdst = u16::from(op.e());
    let frdst = u16::from(op.imm() as u8);
    if count > 4 {
        let wide = |regs: &mut FastRegs<'_>, src: u16, dst: u16, f: fn(Lane16) -> Lane16| {
            for i in 0..u16::from(count) {
                let v = f(regs.rd(src + i));
                regs.wr(dst + i, v);
            }
        };
        for i in 0..u16::from(count) {
            let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
            regs.wr(dst + i, v);
        }
        wide(&mut regs, dst, fdst, Lane16::floor);
        wide(&mut regs, dst, frdst, Lane16::fract);
        return;
    }
    unroll4!(
        count,
        |i| {
            let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
            regs.wr(dst + i, v);
        },
        {}
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(dst + i).floor();
            regs.wr(fdst + i, v);
        },
        {}
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(dst + i).fract();
            regs.wr(frdst + i, v);
        },
        {}
    );
}

/// Interleaved `VecFmaddFloorFract` for register windows that pass the fusion safety check:
/// one lane computes fmadd, floor and fract while its value is still in a register.
#[inline(never)]
pub(super) fn exec_vec_fmadd_floor_fract_interleaved(
    regs: &mut [Lane16; FAST_REG_CAP],
    op: FastOp,
) {
    let mut regs = FastRegs(regs);
    let count = ((op.imm() >> 8) & 0x7F) as u8;
    let (dst, a, c) = (op.ra(), op.rb(), op.rd());
    let s = regs.rd(op.rc());
    let fdst = u16::from(op.e());
    let frdst = u16::from(op.imm() as u8);
    unroll4!(
        count,
        |i| {
            let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
            regs.wr(dst + i, v);
            regs.wr(fdst + i, v.floor());
            regs.wr(frdst + i, v.fract());
        },
        {}
    );
}

/// `VecFmaddS` direct path for counts up to four: the scalar is loaded once and the lane body
/// stays outlined so `run` carries no four-lane fused multiply-add window.
#[inline(never)]
pub(super) fn exec_vec_fmadd_s_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let (dst, a, c) = (op.ra(), op.rb(), op.rd());
    let s = regs.rd(op.rc());
    vec_direct!(regs, op.re(), active, op, all_active, |i| {
        let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
        regs.wr(dst + i, v);
    });
}

/// `VecFmadd` direct path: the same unrolled lane body `run` used to hold, kept outlined so
/// `run` stays compact and the handler stays outlined.
#[inline(never)]
pub(super) fn exec_vec_fmadd_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    vec_direct!(regs, op.re(), active, op, all_active, |i| {
        let v = regs
            .rd(op.rb() + i)
            .mul_add(regs.rd(op.rc() + i), regs.rd(op.rd() + i));
        regs.wr(op.ra() + i, v);
    });
}

#[inline(never)]
pub(super) fn exec_vec_fmsub_s_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let s = regs.rd(op.rc());
    vec_direct!(regs, op.re(), active, op, all_active, |i| {
        let v = regs.rd(op.rb() + i).mul_sub(s, regs.rd(op.rd() + i));
        regs.wr(op.ra() + i, v);
    });
}

#[inline(never)]
pub(super) fn exec_vec_select_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let cond = mask_from_nonzero(regs.rd(op.rb()));
    vec_direct!(regs, op.re(), active, op, all_active, |i| {
        let v = Lane16::select(cond, regs.rd(op.rc() + i), regs.rd(op.rd() + i));
        regs.wr(op.ra() + i, v);
    });
}

#[inline(never)]
pub(super) fn exec_vec_clamp_s_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let (lo, hi) = (regs.rd(op.rc()), regs.rd(op.rd()));
    vec_direct!(regs, op.re(), active, op, all_active, |i| {
        let v = regs.rd(op.rb() + i).max(lo).min(hi);
        regs.wr(op.ra() + i, v);
    });
}

/// Reads `r`, preferring the value already computed for a register named earlier in the chain.
#[inline(always)]
fn chain_read(regs: &FastRegs<'_>, r: u16, known: &[(u16, Lane16)]) -> Lane16 {
    for (reg, v) in known {
        if *reg == r {
            return *v;
        }
    }
    regs.rd(r)
}

/// The aliasing `SubMulAdd` form, rare because the fast pair fusion claims the common shape.
#[inline(never)]
pub(super) fn exec_sub_mul_add_cold(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let b = regs.rd(op.rb());
    let c = chain_read(&regs, op.rc(), &[(op.rb(), b)]);
    let t = b.sub(c);
    regs.wr(op.ra(), t);
    let lo = u16::from(op.imm() as u8);
    let hi = u16::from((op.imm() >> 8) as u8);
    let e = chain_read(&regs, op.re(), &[(op.ra(), t), (op.rb(), b), (op.rc(), c)]);
    let l = chain_read(
        &regs,
        lo,
        &[(op.re(), e), (op.ra(), t), (op.rb(), b), (op.rc(), c)],
    );
    let h = chain_read(
        &regs,
        hi,
        &[
            (op.re(), e),
            (lo, l),
            (op.ra(), t),
            (op.rb(), b),
            (op.rc(), c),
        ],
    );
    let v = e.mul_add(l, h);
    regs.wr(op.rd(), v);
}

/// `MulAdd` followed by a second `MulAdd` reading the first result: two fused products kept in
/// registers. Outlined so `run` stays compact.
#[inline(never)]
pub(super) fn exec_mul_add_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let t = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
    regs.wr(op.ra(), t);
    let lo = u16::from(op.imm() as u8);
    let hi = u16::from((op.imm() >> 8) as u8);
    let v = regs.rd(lo).mul_add(regs.rd(hi), t);
    regs.wr(op.re(), v);
}

/// Marker in the immediate of a `VecBinSmoothU` word whose following two words carry the
/// original `VecBinS` and `VecBinSMulAddS` of the division-mix chain.
pub(super) const MARK_DIV_MIX_CHAIN: u16 = 0x8000;
