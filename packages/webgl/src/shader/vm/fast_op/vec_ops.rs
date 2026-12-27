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

/// Rebuilds the wide vector op for the packed forms that share `exec_vec_op`: the `StepR`/`DivR`
/// elementwise forms, the masked `fmadd` scalar, and the fallback when a count exceeds four.
#[inline(never)]
pub(super) fn exec_vec_op_fast(regs: &mut [Lane16], active: &Lane16, op: FastOp, all_active: bool) {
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

/// A packed `IntBinOp` byte back to its opcode.
#[inline(always)]
pub(super) fn int_bin_from(v: u8) -> IntBinOp {
    match v {
        0 => IntBinOp::Add,
        1 => IntBinOp::Sub,
        2 => IntBinOp::Mul,
        3 => IntBinOp::DivS,
        4 => IntBinOp::DivU,
        5 => IntBinOp::RemS,
        6 => IntBinOp::RemU,
        7 => IntBinOp::MinS,
        8 => IntBinOp::MaxS,
        9 => IntBinOp::MinU,
        10 => IntBinOp::MaxU,
        11 => IntBinOp::Eq,
        12 => IntBinOp::Ne,
        13 => IntBinOp::LtS,
        14 => IntBinOp::LeS,
        15 => IntBinOp::GtS,
        16 => IntBinOp::GeS,
        17 => IntBinOp::LtU,
        18 => IntBinOp::LeU,
        19 => IntBinOp::GtU,
        _ => IntBinOp::GeU,
    }
}

/// A packed `IntUnOp` byte back to its opcode.
#[inline(always)]
pub(super) fn int_un_from(v: u8) -> IntUnOp {
    match v {
        0 => IntUnOp::Neg,
        1 => IntUnOp::AbsS,
        2 => IntUnOp::SignS,
        3 => IntUnOp::BitNot,
        4 => IntUnOp::IntToFloat,
        5 => IntUnOp::UintToFloat,
        6 => IntUnOp::FloatToInt,
        7 => IntUnOp::FloatToUint,
        8 => IntUnOp::IntToBool,
        _ => IntUnOp::BoolToInt,
    }
}

/// A packed `VecBinOp` byte back to its opcode.
#[inline(always)]
pub(super) fn bin_from(v: u16) -> VecBinOp {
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
pub(super) fn un_from(v: u16) -> VecUnOp {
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

/// `VecBinS` `x * s1` followed by `x - s2` or `s2 - x` over the same lane window: one helper
/// call keeps the intermediate product in a register instead of storing and reloading it.
#[inline(never)]
pub(super) fn exec_vec_bin_s_mul_sub_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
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
pub(super) fn exec_vec_bin_s_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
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
pub(super) fn exec_vec_bin_s_mul_mul_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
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
    macro_rules! bin_loop {
        ($method:ident) => {{
            unroll4!(
                count,
                |i| {
                    let v = regs.rd(src + i).$method(s);
                    regs.wr(dst + i, v);
                },
                {}
            );
        }};
    }
    macro_rules! bin_loop_rev {
        ($f:expr) => {{
            unroll4!(
                count,
                |i| {
                    let v = $f(s, regs.rd(src + i));
                    regs.wr(dst + i, v);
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
    unroll4!(
        count,
        |i| {
            let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
            regs.wr(dst + i, v);
        },
        {
            for i in 0..count {
                let v = regs
                    .rd(a + u16::from(i))
                    .mul_add(s, regs.rd(c + u16::from(i)));
                regs.wr(dst + u16::from(i), v);
            }
        }
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(dst + i).floor();
            regs.wr(fdst + i, v);
        },
        {
            for i in 0..count {
                let v = regs.rd(dst + u16::from(i)).floor();
                regs.wr(fdst + u16::from(i), v);
            }
        }
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(dst + i).fract();
            regs.wr(frdst + i, v);
        },
        {
            for i in 0..count {
                let v = regs.rd(dst + u16::from(i)).fract();
                regs.wr(frdst + u16::from(i), v);
            }
        }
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
    unroll4!(
        op.re(),
        |i| {
            let v = regs.rd(a + i).mul_add(s, regs.rd(c + i));
            regs.wr(dst + i, v);
        },
        {
            exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
        }
    );
}

/// `VecFmadd` direct path: the same unrolled lane body `run` used to hold, kept outlined so
/// `run` stays compact and its `exec_cold_fast` call site keeps it from inlining.
#[inline(never)]
pub(super) fn exec_vec_fmadd_fast(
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
pub(super) fn exec_vec_fmsub_s_cold(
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
pub(super) fn exec_vec_select_cold(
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
pub(super) fn exec_vec_clamp_s_cold(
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
pub(super) fn exec_sub_mul_add_cold(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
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
pub(super) fn exec_mul_add_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let t = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
    regs.wr(op.ra(), t);
    let lo = u16::from(op.imm() as u8);
    let hi = u16::from((op.imm() >> 8) as u8);
    let v = regs.rd(lo).mul_add(regs.rd(hi), t);
    regs.wr(op.re(), v);
}

/// Fused compare-or chains (`Lt`/`Gt` into `Or`) and `Sub`/`Abs`/`Max` chains, packed into the
/// existing `DivLt`/`MaxMin` tags with a nonzero immediate marker so `run` needs no new arm.
#[inline(always)]
fn exec_cmp_or_marker(regs: &mut FastRegs, op: FastOp) {
    let marker = (op.imm() >> 8) as u8;
    if marker == 0x01 {
        let v = regs.rd(op.rb());
        let lt = v.lt(regs.rd(op.rc()));
        let gt = v.gt(regs.rd(op.rd()));
        regs.wr(op.re(), lt);
        regs.wr(u16::from(op.imm() as u8), gt);
        regs.wr(op.ra(), lt.or(gt));
        return;
    }
    let v = regs.rd(op.rb());
    let operand = regs.rd(op.rc());
    let cmp_dst = op.re();
    let other = op.rd();
    let other_old = if other == cmp_dst {
        None
    } else {
        Some(regs.rd(other))
    };
    let cmp = if marker == 0x02 {
        v.lt(operand)
    } else {
        v.gt(operand)
    };
    let other_v = other_old.unwrap_or(cmp);
    regs.wr(cmp_dst, cmp);
    regs.wr(op.ra(), cmp.or(other_v));
}

#[inline(always)]
fn exec_sub_abs_max_marker(regs: &mut FastRegs, op: FastOp) {
    let (sub_dst, sub_a, sub_b) = (op.ra(), op.rb(), op.rc());
    let (abs_dst, max_dst) = (op.rd(), op.re());
    let other = u16::from(op.imm() as u8);
    let abs_first = op.imm() & 0x200 == 0;
    let t = regs.rd(sub_a).sub(regs.rd(sub_b));
    regs.wr(sub_dst, t);
    let abs_t = t.abs();
    regs.wr(abs_dst, abs_t);
    let other_v = if other == abs_dst {
        abs_t
    } else if other == sub_dst {
        t
    } else {
        regs.rd(other)
    };
    let v = if abs_first {
        abs_t.max(other_v)
    } else {
        other_v.max(abs_t)
    };
    regs.wr(max_dst, v);
}

/// Marker bits in the immediate of the shared math-pair tags; each marker routes to its own
/// outlined handler so `run` dispatches every super-op through `exec_cold_math_pair`.
pub(super) const MARK_MULADD_SQRT: u16 = 0x0100;
pub(super) const MARK_STEP_MUL: u16 = 0x0200;
pub(super) const MARK_ADD_CMP: u16 = 0x0400;
pub(super) const MARK_CHAIN_MUL: u16 = 0x0100;
pub(super) const MARK_NEG_MAX: u16 = 0x0200;
pub(super) const MARK_ADD_STEP: u16 = 0x0400;
pub(super) const MARK_MAX_DIV: u16 = 0x0400;
pub(super) const MARK_DIV_CLAMP: u16 = 0x0400;
pub(super) const MARK_MULADD_DIV: u16 = 0x0800;
pub(super) const MARK_MUL_MULADD: u16 = 0x1000;
pub(super) const FLAG_MULADD_MUL_LEFT: u16 = 0x2000;
pub(super) const MARK_MULADD_SQRT3: u16 = 0x4000;
pub(super) const MARK_DIV_MIX_CHAIN: u16 = 0x8000;
pub(super) const MARK_MULADD_CHAIN_MUL: u16 = 0x8000;

#[inline(always)]
fn step_one(edge: Lane16, x: Lane16) -> Lane16 {
    x.ge(edge).and(Lane16::splat_f32(1.0))
}

/// Handles the marker-encoded math pair and chain super-ops; false for the original tags so
/// `exec_cold_math_pair` keeps their paths unchanged.
fn exec_marked_math_pair(regs: &mut FastRegs, op: FastOp) -> bool {
    let imm = op.imm();
    let marker = imm & 0xFF00;
    let flags = imm & 0x00FF;
    match op.tag() {
        Tag::SubMin => {
            if marker == MARK_MULADD_SQRT {
                let t = regs
                    .rd(u16::from(op.b()))
                    .mul_add(regs.rd(u16::from(op.c())), regs.rd(u16::from(op.d())));
                regs.wr(u16::from(op.a()), t);
                regs.wr(u16::from(op.e()), t.sqrt());
                return true;
            }
            if marker == MARK_STEP_MUL {
                let s = step_one(regs.rd(u16::from(op.b())), regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), s);
                let other = if op.e() == op.a() {
                    s
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let v = if flags & 1 != 0 {
                    s.mul(other)
                } else {
                    other.mul(s)
                };
                regs.wr(u16::from(op.d()), v);
                return true;
            }
            if marker == MARK_ADD_CMP {
                let t = regs.rd(u16::from(op.b())).add(regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), t);
                let other = if op.e() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let (left, right) = if flags & 1 != 0 {
                    (t, other)
                } else {
                    (other, t)
                };
                let v = if flags & 2 != 0 {
                    left.gt(right)
                } else {
                    left.lt(right)
                };
                regs.wr(u16::from(op.d()), v);
                return true;
            }
            false
        }
        Tag::SubMax => {
            if marker == MARK_CHAIN_MUL {
                let t = regs.rd(u16::from(op.b())).mul(regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), t);
                let other = if op.e() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let v = if flags & 1 != 0 {
                    t.mul(other)
                } else {
                    other.mul(t)
                };
                regs.wr(u16::from(op.d()), v);
                return true;
            }
            if marker == MARK_NEG_MAX {
                let t = regs.rd(u16::from(op.b())).neg();
                regs.wr(u16::from(op.a()), t);
                let other = if op.d() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.d()))
                };
                let v = if flags & 1 != 0 {
                    t.max(other)
                } else {
                    other.max(t)
                };
                regs.wr(u16::from(op.c()), v);
                return true;
            }
            if marker == MARK_ADD_STEP {
                let t = regs.rd(u16::from(op.b())).add(regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), t);
                let other = if op.e() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let v = if flags & 1 != 0 {
                    step_one(t, other)
                } else {
                    step_one(other, t)
                };
                regs.wr(u16::from(op.d()), v);
                return true;
            }
            false
        }
        Tag::DivLt => {
            if imm >> 8 != MARK_MAX_DIV >> 8 {
                return false;
            }
            let m = regs.rd(u16::from(op.d())).max(regs.rd(u16::from(op.e())));
            regs.wr(u16::from(op.c()), m);
            let num = if op.b() == op.c() {
                m
            } else {
                regs.rd(u16::from(op.b()))
            };
            regs.wr(u16::from(op.a()), num.div(m));
            true
        }
        Tag::MaxMin => {
            let hi = imm >> 8;
            if hi & (MARK_MULADD_CHAIN_MUL >> 8) != 0 {
                let t = regs
                    .rd(u16::from(op.b()))
                    .mul_add(regs.rd(u16::from(op.c())), regs.rd(u16::from(op.d())));
                regs.wr(u16::from(op.a()), t);
                let other_reg = u16::from(flags as u8);
                let other = if other_reg == u16::from(op.a()) {
                    t
                } else {
                    regs.rd(other_reg)
                };
                let (left, right) = if imm & FLAG_MULADD_MUL_LEFT != 0 {
                    (t, other)
                } else {
                    (other, t)
                };
                regs.wr(u16::from(op.e()), left.mul(right));
                return true;
            }
            if hi & (MARK_MULADD_SQRT3 >> 8) != 0 {
                let sq = regs.rd(u16::from(op.b()));
                let t = sq.mul(sq);
                regs.wr(u16::from(op.a()), t);
                let other = if op.d() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.d()))
                };
                let addend_reg = u16::from(flags as u8);
                let addend = if addend_reg == u16::from(op.a()) {
                    t
                } else {
                    regs.rd(addend_reg)
                };
                let (left, right) = if imm & FLAG_MULADD_MUL_LEFT != 0 {
                    (t, other)
                } else {
                    (other, t)
                };
                let v = left.mul_add(right, addend);
                regs.wr(u16::from(op.c()), v);
                regs.wr(u16::from(op.e()), v.sqrt());
                return true;
            }
            if marker == MARK_DIV_CLAMP {
                let q = regs.rd(u16::from(op.b())).div(regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), q);
                let lo = if op.e() == op.a() {
                    q
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let hi_reg = u16::from(flags as u8);
                let hi = if hi_reg == u16::from(op.a()) {
                    q
                } else {
                    regs.rd(hi_reg)
                };
                regs.wr(u16::from(op.d()), q.max(lo).min(hi));
                return true;
            }
            if marker == MARK_MULADD_DIV {
                let t = regs
                    .rd(u16::from(op.b()))
                    .mul_add(regs.rd(u16::from(op.c())), regs.rd(u16::from(op.d())));
                regs.wr(u16::from(op.a()), t);
                let num_reg = u16::from(flags as u8);
                let num = if num_reg == u16::from(op.a()) {
                    t
                } else {
                    regs.rd(num_reg)
                };
                regs.wr(u16::from(op.e()), num.div(t));
                return true;
            }
            if hi == MARK_MUL_MULADD >> 8 || hi == (MARK_MUL_MULADD | FLAG_MULADD_MUL_LEFT) >> 8 {
                let t = regs.rd(u16::from(op.b())).mul(regs.rd(u16::from(op.c())));
                regs.wr(u16::from(op.a()), t);
                let other = if op.e() == op.a() {
                    t
                } else {
                    regs.rd(u16::from(op.e()))
                };
                let addend_reg = u16::from(flags as u8);
                let addend = if addend_reg == u16::from(op.a()) {
                    t
                } else {
                    regs.rd(addend_reg)
                };
                let (left, right) = if hi & 0x20 != 0 {
                    (t, other)
                } else {
                    (other, t)
                };
                regs.wr(u16::from(op.d()), left.mul_add(right, addend));
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Fused `MulAddUnaryMulFract`-style non-hot math pairs kept out of the dispatch loop.
#[inline(never)]
pub(super) fn exec_cold_math_pair(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    if exec_marked_math_pair(&mut regs, op) {
        return;
    }
    if op.tag() == Tag::DivLt && op.imm() & 0xFF00 != 0 {
        exec_cmp_or_marker(&mut regs, op);
        return;
    }
    if op.tag() == Tag::MaxMin && op.imm() & 0x100 != 0 {
        exec_sub_abs_max_marker(&mut regs, op);
        return;
    }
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
