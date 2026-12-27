// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::FAST_REG_CAP;
use super::encode::span_tag_supported;
use super::math_ops::dot3_1;
use super::vec_ops::{bin_from, int_bin_from, int_un_from, un_from};
use super::{FastOp, Tag};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{IntBinOp, IntUnOp, VecBinOp, VecUnOp};

/// One `VecBinOp` over one scalar lane, matching `vm::bin_apply` for the uniform-span path.
#[inline(always)]
fn bin_apply1(op: VecBinOp, a: f32, b: f32) -> f32 {
    match op {
        VecBinOp::Add => a + b,
        VecBinOp::Sub => a - b,
        VecBinOp::Mul => a * b,
        VecBinOp::Div => a / b,
        VecBinOp::Min => a.min(b),
        VecBinOp::Max => a.max(b),
        VecBinOp::Step => {
            if b >= a {
                1.0
            } else {
                0.0
            }
        }
        VecBinOp::StepR => {
            if a >= b {
                1.0
            } else {
                0.0
            }
        }
        VecBinOp::SubR => b - a,
        VecBinOp::DivR => b / a,
    }
}

/// Scalar wrappers around the `Lane4` transcendental polynomials for the uniform span. Each is
/// outlined so its constant vectors stay in its own frame instead of hoisting into
/// `exec_uniform_span`'s span loop and spilling there.
macro_rules! span_math {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name(x: f32) -> f32 {
            Lane4::splat_f32(x).$method().to_f32s()[0]
        }
    };
}
span_math!(span_sin, sin);
span_math!(span_cos, cos);
span_math!(span_exp2, exp2);
span_math!(span_log2, log2);
span_math!(span_asin, asin);
span_math!(span_acos, acos);
span_math!(span_tanh, tanh);
span_math!(span_tan, tan);
span_math!(span_atan, atan);
span_math!(span_sinh, sinh);
span_math!(span_cosh, cosh);
span_math!(span_exp, exp);
span_math!(span_log, log);

/// Dispatches one packed unary transcendental opcode to its scalar `Lane4` wrapper.
#[inline(never)]
fn span_unary(code: u8, x: f32) -> f32 {
    match code {
        0 => span_sin(x),
        1 => span_cos(x),
        2 => span_exp2(x),
        3 => span_log2(x),
        4 => span_asin(x),
        5 => span_acos(x),
        6 => span_tanh(x),
        7 => span_tan(x),
        8 => span_atan(x),
        9 => span_sinh(x),
        10 => span_cosh(x),
        11 => span_exp(x),
        _ => span_log(x),
    }
}

/// `sin` and `cos` of one scalar lane through the shared `Lane4` argument reduction. Writes
/// lane 0 of both destinations directly so the pair never returns through a stack slot.
#[inline(never)]
fn span_sincos(regs: &mut [Lane16; FAST_REG_CAP], sin_dst: u8, cos_dst: u8, x: f32) {
    let (s, c) = Lane4::splat_f32(x).sin_cos();
    let s = Lane4::splat_f32(s.to_f32s()[0]);
    let c = Lane4::splat_f32(c.to_f32s()[0]);
    regs[usize::from(sin_dst)].0[0] = s;
    regs[usize::from(cos_dst)].0[0] = c;
}

/// Scalar `pow` through the `Lane4` polynomial.
#[inline(never)]
fn span_pow(a: f32, b: f32) -> f32 {
    Lane4::splat_f32(a).pow(Lane4::splat_f32(b)).to_f32s()[0]
}

/// Scalar `atan2` through the `Lane4` polynomial.
#[inline(never)]
fn span_atan2(a: f32, b: f32) -> f32 {
    Lane4::splat_f32(a).atan2(Lane4::splat_f32(b)).to_f32s()[0]
}

/// One `VecUnOp` over one scalar lane. The transcendentals keep the `Lane4` polynomials so a
/// uniform span stays bit-identical to the 16-wide path; every other op is plain `f32`.
#[inline(always)]
fn un_apply1(op: VecUnOp, a: f32) -> f32 {
    match op {
        VecUnOp::Neg => -a,
        VecUnOp::Abs => a.abs(),
        VecUnOp::Sqrt => a.sqrt(),
        VecUnOp::Floor => a.floor(),
        VecUnOp::Fract => fract1(a),
        VecUnOp::Exp => span_exp(a),
        VecUnOp::Exp2 => span_exp2(a),
        VecUnOp::Sin => span_sin(a),
        VecUnOp::Cos => span_cos(a),
    }
}

/// GLSL `fract` on one lane, spelled exactly as `Lane4::fract`.
#[inline(always)]
fn fract1(a: f32) -> f32 {
    (a - a.floor()).min(f32::from_bits(0x3F7F_FFFF))
}

/// `a * b + c` with the rounding `Lane16::mul_add` uses: one FMA on host and under
/// `+relaxed-simd`, a separate multiply and add under plain `+simd128`, so the scalar span
/// stays bit-identical to the 16-wide path on every target.
#[inline(always)]
fn madd1(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "relaxed-simd")))]
    {
        a * b + c
    }
    #[cfg(not(all(target_arch = "wasm32", not(target_feature = "relaxed-simd"))))]
    {
        a.mul_add(b, c)
    }
}

/// A comparison result as the VM's all-ones/zero lane mask, matching `Lane4`'s `cmp2`.
#[inline(always)]
fn cmp1(cond: bool) -> f32 {
    let mask: i32 = -(cond as i32);
    f32::from_bits(mask as u32)
}

/// One scalar comparison on lane 0, outlined so its mask constants stay out of the span loop.
#[inline(never)]
fn span_cmp(tag: u8, a: f32, b: f32) -> f32 {
    let cond = match tag {
        Tag::Lt => a < b,
        Tag::Le => a <= b,
        Tag::Gt => a > b,
        Tag::Ge => a >= b,
        Tag::Eq => a == b,
        _ => a != b,
    };
    cmp1(cond)
}

/// One quad of a raw 32-bit `IntBinOp`, matching the VM's `exec_int_bin` lanes.
fn int_bin_lane4(op: IntBinOp, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        IntBinOp::Add => a.i32_add(b),
        IntBinOp::Sub => a.i32_sub(b),
        IntBinOp::Mul => a.i32_mul(b),
        IntBinOp::DivS => a.i32_div(b),
        IntBinOp::DivU => a.u32_div(b),
        IntBinOp::RemS => a.i32_rem(b),
        IntBinOp::RemU => a.u32_rem(b),
        IntBinOp::MinS => a.i32_min(b),
        IntBinOp::MaxS => a.i32_max(b),
        IntBinOp::MinU => a.u32_min(b),
        IntBinOp::MaxU => a.u32_max(b),
        IntBinOp::Eq => a.i32_eq(b),
        IntBinOp::Ne => a.i32_ne(b),
        IntBinOp::LtS => a.i32_lt(b),
        IntBinOp::LeS => a.i32_le(b),
        IntBinOp::GtS => a.i32_gt(b),
        IntBinOp::GeS => a.i32_ge(b),
        IntBinOp::LtU => a.u32_lt(b),
        IntBinOp::LeU => a.u32_le(b),
        IntBinOp::GtU => a.u32_gt(b),
        IntBinOp::GeU => a.u32_ge(b),
    }
}

/// One quad of a raw 32-bit `IntUnOp` and its conversions, matching `exec_int_un`.
fn int_un_lane4(op: IntUnOp, v: Lane4) -> Lane4 {
    match op {
        IntUnOp::Neg => v.i32_neg(),
        IntUnOp::AbsS => v.i32_abs(),
        IntUnOp::SignS => v.i32_sign(),
        IntUnOp::BitNot => v.bit_not_raw(),
        IntUnOp::IntToFloat => v.i32_to_f32(),
        IntUnOp::UintToFloat => v.u32_to_f32(),
        IntUnOp::FloatToInt => v.f32_to_i32(),
        IntUnOp::FloatToUint => v.f32_to_u32(),
        IntUnOp::IntToBool => v.i32_to_bool(),
        IntUnOp::BoolToInt => v.bool_to_i32(),
    }
}

/// Raw 32-bit integer op on quad 0 of the uniform span, using the same `Lane4` methods as the
/// VM's `exec_int_bin` and `exec_int_un`.
#[inline(never)]
fn exec_int_span(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let dst = usize::from(op.a());
    if op.tag() == Tag::IntBin {
        let a = usize::from(op.b());
        let b = usize::from(op.c());
        let v = int_bin_lane4(int_bin_from(op.d()), regs[a].0[0], regs[b].0[0]);
        regs[dst].0[0] = v;
    } else {
        let src = usize::from(op.b());
        let v = int_un_lane4(int_un_from(op.c()), regs[src].0[0]);
        regs[dst].0[0] = v;
    }
}

#[inline(always)]
fn span_get(regs: &[Lane16; FAST_REG_CAP], r: u16) -> f32 {
    regs[usize::from(r as u8)].0[0].to_f32s()[0]
}

#[inline(always)]
fn span_put(regs: &mut [Lane16; FAST_REG_CAP], r: u16, v: f32) {
    regs[usize::from(r as u8)].0[0] = Lane4::splat_f32(v);
}

/// Three-lane vector op on scalar lane 0, outlined to keep the span loop free of three-register
/// live sets.
#[inline(never)]
fn span_vec3_op(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Cross3 => {
            let (a, b, d) = (op.rb(), op.rc(), op.ra());
            let (a0, a1, a2) = (
                span_get(regs, a),
                span_get(regs, a.wrapping_add(1)),
                span_get(regs, a.wrapping_add(2)),
            );
            let (b0, b1, b2) = (
                span_get(regs, b),
                span_get(regs, b.wrapping_add(1)),
                span_get(regs, b.wrapping_add(2)),
            );
            span_put(regs, d, a1 * b2 - a2 * b1);
            span_put(regs, d.wrapping_add(1), a2 * b0 - a0 * b2);
            span_put(regs, d.wrapping_add(2), a0 * b1 - a1 * b0);
        }
        Tag::Reflect3 => {
            let (i, n, d) = (op.rb(), op.rc(), op.ra());
            let (i0, i1, i2) = (
                span_get(regs, i),
                span_get(regs, i.wrapping_add(1)),
                span_get(regs, i.wrapping_add(2)),
            );
            let (n0, n1, n2) = (
                span_get(regs, n),
                span_get(regs, n.wrapping_add(1)),
                span_get(regs, n.wrapping_add(2)),
            );
            let s = 2.0 * ((n0 * i0 + n1 * i1) + n2 * i2);
            span_put(regs, d, i0 - s * n0);
            span_put(regs, d.wrapping_add(1), i1 - s * n1);
            span_put(regs, d.wrapping_add(2), i2 - s * n2);
        }
        Tag::Smoothstep => {
            let flags = op.imm() as u8;
            let (x, e0, e1) = (op.rb(), op.rc(), op.rd());
            let lane = |base: u16, bit: u8, k: u16| -> u16 {
                if flags & bit != 0 {
                    base
                } else {
                    base.wrapping_add(k)
                }
            };
            for k in 0..u16::from(op.e()) {
                let num = span_get(regs, lane(x, 0b100, k)) - span_get(regs, lane(e0, 0b1, k));
                let d = span_get(regs, lane(e1, 0b10, k));
                let raw = if flags & 0b1000 != 0 {
                    num * d
                } else {
                    num / (d - span_get(regs, lane(e0, 0b1, k)))
                };
                #[allow(clippy::manual_clamp)]
                let t = raw.max(0.0).min(1.0);
                span_put(regs, op.ra().wrapping_add(k), t * t * (3.0 - 2.0 * t));
            }
        }
        _ => {}
    }
}

/// Multi-lane vector ops on scalar lane 0, outlined so their lane loops stay out of the span
/// dispatch frame.
#[inline(never)]
fn span_vec_op(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Dot3 => {
            let (a, b) = (op.rb(), op.rc());
            let v = dot3_1(
                span_get(regs, a),
                span_get(regs, b),
                span_get(regs, a.wrapping_add(1)),
                span_get(regs, b.wrapping_add(1)),
                span_get(regs, a.wrapping_add(2)),
                span_get(regs, b.wrapping_add(2)),
            );
            span_put(regs, op.ra(), v);
        }
        Tag::VecMov => {
            for i in 0..op.rd() {
                let v = span_get(regs, op.rb().wrapping_add(i));
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecBin => {
            let opcode = bin_from(op.re());
            for i in 0..op.rd() {
                let v = bin_apply1(
                    opcode,
                    span_get(regs, op.rb().wrapping_add(i)),
                    span_get(regs, op.rc().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecBinS => {
            let opcode = bin_from(op.re());
            let s = span_get(regs, op.rc());
            for i in 0..op.rd() {
                let v = bin_apply1(opcode, span_get(regs, op.rb().wrapping_add(i)), s);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecUn => {
            let opcode = un_from(op.re());
            for i in 0..op.rd() {
                let v = un_apply1(opcode, span_get(regs, op.rb().wrapping_add(i)));
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmaddS => {
            let s = span_get(regs, op.rc());
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    s,
                    span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmadd => {
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    span_get(regs, op.rc().wrapping_add(i)),
                    span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmsubS => {
            let s = span_get(regs, op.rc());
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    s,
                    -span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecMixS => {
            let t = span_get(regs, op.rd());
            for i in 0..op.re() {
                let a = span_get(regs, op.rb().wrapping_add(i));
                let v = madd1(span_get(regs, op.rc().wrapping_add(i)) - a, t, a);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecClampS => {
            let (lo, hi) = (span_get(regs, op.rc()), span_get(regs, op.rd()));
            for i in 0..op.re() {
                let v = span_get(regs, op.rb().wrapping_add(i)).max(lo).min(hi);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        _ => {}
    }
}

/// Broadcasts lane 0 of every register a span wrote into all four quads. The write ranges mirror
/// the supported span tags, so an unsupported tag stays untouched exactly as the evaluator left
/// it.
#[inline(never)]
fn span_splat_written(span: &[FastOp], regs: &mut [Lane16; FAST_REG_CAP]) {
    macro_rules! splat {
        ($r:expr) => {{
            let r = usize::from(($r) as u8);
            let s = Lane4::splat_bits(regs[r].0[0].to_u32s()[0]);
            regs[r] = Lane16([s; 4]);
        }};
    }
    macro_rules! splat_range {
        ($base:expr, $count:expr) => {{
            for i in 0..$count {
                splat!($base.wrapping_add(u16::from(i)));
            }
        }};
    }
    for op in span {
        match op.tag() {
            Tag::SinCos => {
                splat!(op.ra());
                splat!(op.rb());
            }
            Tag::Cross3 | Tag::Reflect3 => splat_range!(op.ra(), 3u8),
            Tag::Smoothstep => splat_range!(op.ra(), op.e()),
            Tag::VecMov | Tag::VecBin | Tag::VecBinS | Tag::VecUn => {
                splat_range!(op.ra(), op.rd())
            }
            Tag::VecFmaddS | Tag::VecFmadd | Tag::VecFmsubS | Tag::VecMixS | Tag::VecClampS => {
                splat_range!(op.ra(), op.re())
            }
            tag if span_tag_supported(tag) => splat!(op.ra()),
            _ => {}
        }
    }
}

/// Executes one statically uniform span on scalar `f32` lane 0 and splats every register it wrote.
/// The span is pure and lane-wise, so one lane gives the same bits as four `Lane16` quads; only
/// the transcendentals keep a `Lane4` so their polynomials round identically. The `Tag::Slow` arm
/// below is the second call site that keeps `wasm-opt -O3` from inlining this.
#[inline(never)]
pub(super) fn exec_uniform_span(
    span: &[FastOp],
    const_pool: &[u32],
    regs: &mut [Lane16; FAST_REG_CAP],
) {
    // Lane 0 of every written register lives in quad 0 of its slot; the other quads stay stale
    // until `span_splat_written` broadcasts lane 0 once after the span. The `as u8` mirrors
    // `FastRegs`' truncating index so a hand-built stream cannot panic here.
    macro_rules! get {
        ($r:expr) => {{
            let r = usize::from(($r) as u8);
            regs[r].0[0].to_f32s()[0]
        }};
    }
    macro_rules! put {
        ($r:expr, $v:expr) => {{
            let r = usize::from(($r) as u8);
            regs[r].0[0] = Lane4::splat_f32($v);
        }};
    }
    for op in span {
        match op.tag() {
            Tag::Mov => {
                let v = get!(op.rb());
                put!(op.ra(), v);
            }
            Tag::LoadConst => {
                let bits = const_pool.get(op.imm() as usize).copied().unwrap_or(0);
                put!(op.ra(), f32::from_bits(bits));
            }
            Tag::Add => {
                let v = get!(op.rb()) + get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Sub => {
                let v = get!(op.rb()) - get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Mul => {
                let v = get!(op.rb()) * get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Div => {
                let v = get!(op.rb()) / get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::MulAdd => {
                let v = madd1(get!(op.rb()), get!(op.rc()), get!(op.rd()));
                put!(op.ra(), v);
            }
            Tag::Neg => {
                let v = -get!(op.rb());
                put!(op.ra(), v);
            }
            Tag::Min => {
                let v = get!(op.rb()).min(get!(op.rc()));
                put!(op.ra(), v);
            }
            Tag::Max => {
                let v = get!(op.rb()).max(get!(op.rc()));
                put!(op.ra(), v);
            }
            Tag::Sqrt => {
                let v = get!(op.rb()).sqrt();
                put!(op.ra(), v);
            }
            Tag::Rsqrt => {
                let v = 1.0 / get!(op.rb()).sqrt();
                put!(op.ra(), v);
            }
            Tag::Abs => {
                let v = get!(op.rb()).abs();
                put!(op.ra(), v);
            }
            Tag::Floor => {
                let v = get!(op.rb()).floor();
                put!(op.ra(), v);
            }
            Tag::Fract => {
                let v = fract1(get!(op.rb()));
                put!(op.ra(), v);
            }
            Tag::IntBin | Tag::IntUn => exec_int_span(regs, *op),
            Tag::Dot3
            | Tag::VecMov
            | Tag::VecBin
            | Tag::VecBinS
            | Tag::VecUn
            | Tag::VecFmaddS
            | Tag::VecFmadd
            | Tag::VecFmsubS
            | Tag::VecMixS
            | Tag::VecClampS => {
                span_vec_op(regs, *op);
            }
            Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => {
                span_vec3_op(regs, *op);
            }
            Tag::UnaryMath => {
                let v = span_unary(op.rc() as u8, get!(op.rb()));
                put!(op.ra(), v);
            }
            Tag::SinCos => {
                let x = get!(op.rc());
                span_sincos(regs, op.a(), op.b(), x);
            }
            Tag::BinaryMath => {
                let v = if op.rd() == 0 {
                    span_pow(get!(op.rb()), get!(op.rc()))
                } else {
                    span_atan2(get!(op.rb()), get!(op.rc()))
                };
                put!(op.ra(), v);
            }
            Tag::Lt | Tag::Le | Tag::Gt | Tag::Ge | Tag::Eq | Tag::Ne => {
                let v = span_cmp(op.tag(), get!(op.rb()), get!(op.rc()));
                put!(op.ra(), v);
            }
            _ => {}
        }
    }
    span_splat_written(span, regs);
}
