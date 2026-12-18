// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_abs, f32x4_convert_i32x4, f32x4_ge, f32x4_lt, f32x4_mul, f32x4_ne, f32x4_splat,
    f32x4_sub, f32x4_trunc, i8x16_bitmask, i32x4, i32x4_add, i32x4_eq, i32x4_extract_lane,
    i32x4_max, i32x4_shl, i32x4_shr, i32x4_shuffle, i32x4_splat, i32x4_sub, u32x4_shr, v128,
    v128_and, v128_or, v128_xor,
};
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
use core::arch::wasm32::{f32x4_relaxed_max, f32x4_relaxed_min};
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
use core::arch::wasm32::{f32x4_pmax, f32x4_pmin};
use crate::shader::ir::{BitCast, BitUnOp, IntBinOp, IntUnOp, Op};

use super::util::{lane4_from_halves, lane4_halves, mask_from_nonzero, rd_lane4, wr_lane4};
use super::{rd, wr, RegFile};

/// Matches `math::TRIG_FAST_LIMIT`: angles past this bound take the exact scalar path.
const TRIG_FAST_LIMIT: f32 = 65_536.0;

/// Every lane inside the fast trig range, matching `math::trig_fast_v128`.
#[inline(always)]
fn trig_fast_lane4(x: Lane4) -> bool {
    x.abs().le(Lane4::splat_f32(TRIG_FAST_LIMIT)).mask_all()
}

/// Exact `sin` of a quad outside the fast trig range, matching `math::sin_cos_exact_v128`'s sin
/// half bit for bit. The input crosses as GPR halves and the call returns in xmm1, so no vector
/// is live across the libm calls.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn sin_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).sin()
}

/// Exact `cos` of a quad outside the fast trig range, matching `math::sin_cos_exact_v128`'s cos
/// half bit for bit.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn cos_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).cos()
}

/// Scalar libm wrappers for the exact `tan` path; each crosses in GPRs so no vector register is
/// live across a call.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn sin_bits(x: u32) -> u32 {
    f32::from_bits(x).sin().to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn cos_bits(x: u32) -> u32 {
    f32::from_bits(x).cos().to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn div_bits(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) / f32::from_bits(b)).to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn tan_bits(x: u32) -> u32 {
    div_bits(sin_bits(x), cos_bits(x))
}

/// Exact `tan` of a quad outside the fast trig range, matching `Lane4::tan`'s scalar fallback
/// lane for lane. The four results stay in GPR slots until the final vector is built.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn tan_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    Lane4::from_bits([
        tan_bits(lo as u32),
        tan_bits((lo >> 32) as u32),
        tan_bits(hi as u32),
        tan_bits((hi >> 32) as u32),
    ])
}

/// `log` over one quad, outlined so the cold unary switch keeps no vector live across its frame.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn log_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).log()
}

/// One unary transcendental over a single 2x2 quad, keyed by its packed opcode. Outlined and
/// shared by both register files so the cold switch does not hold a constant vector set per
/// monomorphization.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn un_lane(code: u32, lo: u64, hi: u64) -> Lane4 {
    match code as u8 {
        0 => lane4_from_halves(lo, hi).sin(),
        1 => lane4_from_halves(lo, hi).cos(),
        2 => lane4_from_halves(lo, hi).exp2(),
        3 => lane4_from_halves(lo, hi).log2(),
        4 => lane4_from_halves(lo, hi).asin(),
        5 => lane4_from_halves(lo, hi).acos(),
        6 => lane4_from_halves(lo, hi).tanh(),
        7 => {
            let x = lane4_from_halves(lo, hi);
            if trig_fast_lane4(x) {
                x.tan()
            } else {
                tan_exact_lane4(lo, hi)
            }
        }
        8 => lane4_from_halves(lo, hi).atan(),
        9 => lane4_from_halves(lo, hi).sinh(),
        10 => lane4_from_halves(lo, hi).cosh(),
        11 => lane4_from_halves(lo, hi).exp(),
        _ => log_lane4(lo, hi),
    }
}

/// Maps a unary transcendental `Op` to its packed opcode, destination, and source.
#[inline(always)]
pub(super) fn unary_parts(op: Op) -> Option<(u8, u16, u16)> {
    match op {
        Op::Sin { dst, src } => Some((0, dst, src)),
        Op::Cos { dst, src } => Some((1, dst, src)),
        Op::Exp2 { dst, src } => Some((2, dst, src)),
        Op::Log2 { dst, src } => Some((3, dst, src)),
        Op::Asin { dst, src } => Some((4, dst, src)),
        Op::Acos { dst, src } => Some((5, dst, src)),
        Op::Tanh { dst, src } => Some((6, dst, src)),
        Op::Tan { dst, src } => Some((7, dst, src)),
        Op::Atan { dst, src } => Some((8, dst, src)),
        Op::Sinh { dst, src } => Some((9, dst, src)),
        Op::Cosh { dst, src } => Some((10, dst, src)),
        Op::Exp { dst, src } => Some((11, dst, src)),
        Op::Log { dst, src } => Some((12, dst, src)),
        _ => None,
    }
}

/// One hot unary transcendental over every live quad. Each op gets its own outlined body so
/// the opcode is dispatched once instead of once per quad, and the four quads run straight-line
/// with no loop or switch inside them.
macro_rules! unary_quads {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        pub(super) fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    regs.set_q4(dst, q as u8, v.$method());
                }
            });
        }
    };
}

/// True when every quad has at least one live lane, the per-quad condition the unary
/// transcendentals apply before computing a quad.
#[inline(always)]
fn all_quads_live(active: &Lane16) -> bool {
    active.0[0].mask_any()
        && active.0[1].mask_any()
        && active.0[2].mask_any()
        && active.0[3].mask_any()
}

/// `sin`/`cos` over every live quad. When all four quads have a live lane the four fast
/// polynomials run straight-line with one shared range check; partial masks keep the per-quad
/// path so dead quads retain their old lanes.
macro_rules! unary_trig_quads {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        pub(super) fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            if all_quads_live(active) {
                let x0 = regs.get_q4(src, 0);
                let x1 = regs.get_q4(src, 1);
                let x2 = regs.get_q4(src, 2);
                let x3 = regs.get_q4(src, 3);
                let fast = trig_fast_lane4(x0)
                    & trig_fast_lane4(x1)
                    & trig_fast_lane4(x2)
                    & trig_fast_lane4(x3);
                if fast {
                    regs.set_q4(dst, 0, x0.$method());
                    regs.set_q4(dst, 1, x1.$method());
                    regs.set_q4(dst, 2, x2.$method());
                    regs.set_q4(dst, 3, x3.$method());
                    return;
                }
            }
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    regs.set_q4(dst, q as u8, v.$method());
                }
            });
        }
    };
}

/// One quad of a transcendental with many constants, outlined so the four-quad loop does not
/// hold its constant vectors in one frame (which spilled 13 vectors on x86-64 TurboFan).
macro_rules! quad_op {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4) {
            regs.set_q4(dst, q, a.$method());
        }
    };
}

quad_op!(log2_quad, log2);
quad_op!(log_quad, log);

/// A hot unary transcendental that calls one outlined per-quad helper.
macro_rules! unary_quads_split {
    ($name:ident, $helper:ident) => {
        #[inline(never)]
        pub(super) fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    $helper(regs, dst, q as u8, v);
                }
            });
        }
    };
}

unary_trig_quads!(exec_unary_sin, sin);
unary_trig_quads!(exec_unary_cos, cos);
unary_quads!(exec_unary_exp2, exp2);
unary_quads!(exec_unary_exp, exp);
unary_quads_split!(exec_unary_log2, log2_quad);
unary_quads_split!(exec_unary_log, log_quad);

/// Cold unary transcendentals share one switch per live quad; none is hot enough to deserve
/// its own outlined body.
#[cold]
#[inline(never)]
fn exec_unary_cold<R: RegFile>(regs: &mut R, code: u8, dst: u16, src: u16, active: &Lane16) {
    for q in 0..4u8 {
        if !active.0[usize::from(q)].mask_any() {
            continue;
        }
        let v = regs.get_q4(src, q);
        let (lo, hi) = lane4_halves(v);
        regs.set_q4(dst, q, un_lane(u32::from(code), lo, hi));
    }
}

/// The heavy unary transcendentals, outlined so the hot interpreter loop stays inside L1i.
/// The opcode match is hoisted out of the quad loop, and hot ops have their own small body.
#[inline(never)]
pub(super) fn exec_unary_transcendental<R: RegFile>(
    regs: &mut R,
    code: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    match code {
        0 => exec_unary_sin(regs, dst, src, active),
        1 => exec_unary_cos(regs, dst, src, active),
        2 => exec_unary_exp2(regs, dst, src, active),
        3 => exec_unary_log2(regs, dst, src, active),
        11 => exec_unary_exp(regs, dst, src, active),
        12 => exec_unary_log(regs, dst, src, active),
        _ => exec_unary_cold(regs, code, dst, src, active),
    }
}

/// One quad of `SinCos`: the paired fast path in range and exact scalars outside it, written
/// straight into the two destination quads.
#[inline(never)]
fn sincos_quad<R: RegFile>(regs: &mut R, dst_sin: u16, dst_cos: u16, q: u8, a: Lane4) {
    if trig_fast_lane4(a) {
        let (s, c) = a.sin_cos();
        regs.set_q4(dst_sin, q, s);
        regs.set_q4(dst_cos, q, c);
    } else {
        let (lo, hi) = lane4_halves(a);
        let s = sin_exact_lane4(lo, hi);
        regs.set_q4(dst_sin, q, s);
        let c = cos_exact_lane4(lo, hi);
        regs.set_q4(dst_cos, q, c);
    }
}

/// `Sin` and `Cos` of one source, sharing a single argument reduction per live quad.
#[inline(never)]
pub(super) fn exec_sincos<R: RegFile>(
    regs: &mut R,
    dst_sin: u16,
    dst_cos: u16,
    src: u16,
    active: &Lane16,
) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            let v = regs.get_q4(src, q as u8);
            sincos_quad(regs, dst_sin, dst_cos, q as u8, v);
        }
    });
}

/// `log2(1 + f) / f` minimax coefficients, matching `math::LOG2_C` so the positive-exponent
/// `pow` fast path rounds identically to `Lane4::pow`.
const LOG2_C: [f32; 7] = [
    1.442_696_5,
    -0.721_364,
    0.480_629_15,
    -0.359_350_65,
    0.295_633_6,
    -0.269_506_28,
    0.172_128_74,
];

/// `log2` of positive finite input, bit-identical to `math::log2_pos_fast_v128` (wasm) and
/// `log2_pos_fast_f32` (host), including the non-finite pass-through.
#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn log2_pos_fast_lane4(x: Lane4) -> Lane4 {
    const BIAS_BITS: i32 = 0x3f35_04f3;
    let c = i32x4_max(x.0, i32x4_splat(f32::MIN_POSITIVE.to_bits() as i32));
    let u = i32x4_sub(c, i32x4_splat(BIAS_BITS));
    let e = Lane4(f32x4_convert_i32x4(i32x4_shr(u, 23)));
    let m = Lane4(i32x4_add(
        v128_and(u, i32x4_splat(0x007f_ffff)),
        i32x4_splat(BIAS_BITS),
    ));
    let f = m.sub(Lane4::splat_f32(1.0));
    let f2 = f.mul(f);
    let f4 = f2.mul(f2);
    let p01 = Lane4::splat_f32(LOG2_C[1]).mul_add(f, Lane4::splat_f32(LOG2_C[0]));
    let p23 = Lane4::splat_f32(LOG2_C[3]).mul_add(f, Lane4::splat_f32(LOG2_C[2]));
    let p45 = Lane4::splat_f32(LOG2_C[5]).mul_add(f, Lane4::splat_f32(LOG2_C[4]));
    let p6 = Lane4::splat_f32(LOG2_C[6]).mul_add(f2, p45);
    let p = f4.mul_add(p6, f2.mul_add(p23, p01));
    let y = f.mul_add(p, e);
    let nonfinite = x.sub(x).ne(Lane4::zero());
    Lane4::select(nonfinite, x, y)
}

/// Host `log2_pos_fast_lane4`; see the wasm form above.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn log2_pos_fast_lane4(x: Lane4) -> Lane4 {
    const BIAS_BITS: i32 = 0x3f35_04f3;
    let bits = x.to_bits();
    let u = core::array::from_fn::<i32, 4, _>(|i| {
        (bits[i] as i32)
            .max(f32::MIN_POSITIVE.to_bits() as i32)
            .wrapping_sub(BIAS_BITS)
    });
    let e = Lane4::from_bits(core::array::from_fn(|i| ((u[i] >> 23) as f32).to_bits()));
    let m = Lane4::from_bits(core::array::from_fn(|i| {
        ((u[i] & 0x007f_ffff) + BIAS_BITS) as u32
    }));
    let f = m.sub(Lane4::splat_f32(1.0));
    let f2 = f.mul(f);
    let f4 = f2.mul(f2);
    let p01 = Lane4::splat_f32(LOG2_C[1]).mul_add(f, Lane4::splat_f32(LOG2_C[0]));
    let p23 = Lane4::splat_f32(LOG2_C[3]).mul_add(f, Lane4::splat_f32(LOG2_C[2]));
    let p45 = Lane4::splat_f32(LOG2_C[5]).mul_add(f, Lane4::splat_f32(LOG2_C[4]));
    let p6 = Lane4::splat_f32(LOG2_C[6]).mul_add(f2, p45);
    let p = f4.mul_add(p6, f2.mul_add(p23, p01));
    let y = f.mul_add(p, e);
    let nonfinite = x.sub(x).ne(Lane4::zero());
    Lane4::select(nonfinite, x, y)
}

/// `pow` with a positive exponent `y` already splatted across the quad: skips the `exp == 0`
/// select of `Lane4::pow`, since `y > 0` never takes it.
#[cfg(any(test, not(all(target_arch = "wasm32", target_feature = "simd128"))))]
#[inline(always)]
fn pow_positive_uniform_lane4(x: Lane4, y: Lane4) -> Lane4 {
    let zero = Lane4::zero();
    let raw = log2_pos_fast_lane4(x).mul(y).exp2();
    Lane4::select(x.le(zero), zero, raw)
}

/// A register whose 16 lanes are all the same finite positive exponent.
#[inline(always)]
pub(super) fn uniform_positive_lane16(v: Lane16) -> Option<f32> {
    let y = v.0[0].to_f32s()[0];
    if !(y.is_finite() && y > 0.0) {
        return None;
    }
    let splat = Lane4::splat_f32(y);
    if v.eq(Lane16([splat; 4])).mask_all() {
        Some(y)
    } else {
        None
    }
}

/// One `pow` or `atan2` quad, outlined so the four-quad loop does not hold either
/// transcendental's constant vectors in one frame (which spilled 13 vectors on x86-64).
/// The destination is written in place, so the call has no aggregate return slot.
#[inline(never)]
fn pow_quad<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4, b: Lane4) {
    regs.set_q4(dst, q, a.pow(b));
}

#[inline(never)]
fn atan2_quad<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4, b: Lane4) {
    regs.set_q4(dst, q, a.atan2(b));
}

/// First `pow` stage for a uniform positive exponent: `log2(x) * y` for all four quads,
/// folding `x <= 0` to `-127` so `exp2` returns the exact `+0.0` result without a select.
/// Uses a runtime zero from `y - y` so Binaryen shares one splat per constant across quads.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn exec_pow_log2_4quads<R: RegFile>(regs: &mut R, dst: u16, src: u16, y: f32) {
    let z = y - y;
    let zi = (z.to_bits() & 0x7fff_ffff) as i32;
    let bias = i32x4_splat(0x3f35_04f3_i32.wrapping_add(zi));
    let min_pos = i32x4_splat((f32::MIN_POSITIVE.to_bits() as i32).wrapping_add(zi));
    let mant_mask = i32x4_splat(0x007f_ffff_i32.wrapping_add(zi));
    let one = Lane4::splat_f32(1.0 + z);
    let c0 = Lane4::splat_f32(LOG2_C[0] + z);
    let c1 = Lane4::splat_f32(LOG2_C[1] + z);
    let c2 = Lane4::splat_f32(LOG2_C[2] + z);
    let c3 = Lane4::splat_f32(LOG2_C[3] + z);
    let c4 = Lane4::splat_f32(LOG2_C[4] + z);
    let c5 = Lane4::splat_f32(LOG2_C[5] + z);
    let c6 = Lane4::splat_f32(LOG2_C[6] + z);
    let zero = Lane4::splat_f32(z);
    let lo = Lane4::splat_f32(-127.0 + z);
    let ys = Lane4::splat_f32(y);
    let log2_one = |x: Lane4| -> Lane4 {
        let c = Lane4(i32x4_max(x.0, min_pos));
        let u = Lane4(i32x4_sub(c.0, bias));
        let e = Lane4(f32x4_convert_i32x4(i32x4_shr(u.0, 23)));
        let m = Lane4(i32x4_add(v128_and(u.0, mant_mask), bias));
        let f = m.sub(one);
        let f2 = f.mul(f);
        let f4 = f2.mul(f2);
        let p01 = c1.mul_add(f, c0);
        let p23 = c3.mul_add(f, c2);
        let p45 = c5.mul_add(f, c4);
        let p6 = c6.mul_add(f2, p45);
        let p = f4.mul_add(p6, f2.mul_add(p23, p01));
        let v = f.mul_add(p, e);
        let nonfinite = Lane4(f32x4_ne(f32x4_sub(x.0, x.0), zero.0));
        let raw = Lane4::select(nonfinite, x, v).mul(ys);
        Lane4::select(x.le(zero), lo, raw)
    };
    let l0 = log2_one(regs.get_q4(src, 0));
    regs.set_q4(dst, 0, l0);
    let l1 = log2_one(regs.get_q4(src, 1));
    regs.set_q4(dst, 1, l1);
    let l2 = log2_one(regs.get_q4(src, 2));
    regs.set_q4(dst, 2, l2);
    let l3 = log2_one(regs.get_q4(src, 3));
    regs.set_q4(dst, 3, l3);
}

/// Second `pow` stage: `exp2` over all four quads of `dst`, sharing one set of splats.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn exec_pow_exp2_4quads<R: RegFile>(regs: &mut R, dst: u16, y: f32) {
    let z = y - y;
    let zi = (z.to_bits() & 0x7fff_ffff) as i32;
    let lo = Lane4::splat_f32(-127.0 + z);
    let hi = Lane4::splat_f32(128.0 + z);
    let one = Lane4::splat_f32(1.0 + z);
    let e0 = Lane4::splat_f32(6.931_471_8e-1 + z);
    let e2 = Lane4::splat_f32(5.550_357e-2 + z);
    let e3 = Lane4::splat_f32(2.402_234_8e-1 + z);
    let e4 = Lane4::splat_f32(1.339_086_7e-3 + z);
    let e5 = Lane4::splat_f32(9.666_374e-3 + z);
    let exp_bias = i32x4_splat(127_i32.wrapping_add(zi));
    let exp2_one = |v: Lane4| -> Lane4 {
        let x = {
            #[cfg(target_feature = "relaxed-simd")]
            {
                Lane4(f32x4_relaxed_max(lo.0, f32x4_relaxed_min(hi.0, v.0)))
            }
            #[cfg(not(target_feature = "relaxed-simd"))]
            {
                Lane4(f32x4_pmax(f32x4_pmin(v.0, hi.0), lo.0))
            }
        };
        let n = x.round();
        let f = x.sub(n);
        let f2 = f.mul(f);
        let p01 = e0.mul_add(f, one);
        let p23 = e2.mul_add(f, e3);
        let p45 = e4.mul_add(f, e5);
        let p = f2.mul_add(f2.mul_add(p45, p23), p01);
        let exp_bits = Lane4(i32x4_shl(
            i32x4_add(trunc_i32_bounded_v128(n.0), exp_bias),
            23,
        ));
        p.mul(exp_bits)
    };
    let r0 = exp2_one(regs.get_q4(dst, 0));
    regs.set_q4(dst, 0, r0);
    let r1 = exp2_one(regs.get_q4(dst, 1));
    regs.set_q4(dst, 1, r1);
    let r2 = exp2_one(regs.get_q4(dst, 2));
    regs.set_q4(dst, 2, r2);
    let r3 = exp2_one(regs.get_q4(dst, 3));
    regs.set_q4(dst, 3, r3);
}

/// Host `pow` for all four quads with a uniform positive exponent, built from `Lane4::pow`'s
/// own helpers so host parity tests stay bit-identical.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
pub(super) fn exec_pow_4quads_uniform_host<R: RegFile>(
    regs: &mut R,
    dst: u16,
    src: u16,
    y: f32,
    active: &Lane16,
) {
    let ys = Lane4::splat_f32(y);
    for_quads!(q, {
        if active.0[q].mask_any() {
            let x = regs.get_q4(src, q as u8);
            regs.set_q4(dst, q as u8, pow_positive_uniform_lane4(x, ys));
        }
    });
}

/// Four quads of `pow` with a uniform positive exponent; the all-live path shares one set of
/// constants, partial masks keep the per-quad helper so dead quads retain their old lanes.
#[inline(never)]
pub(super) fn exec_pow_4quads_uniform<R: RegFile>(
    regs: &mut R,
    dst: u16,
    src: u16,
    y: f32,
    active: &Lane16,
) {
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = (dst, src);
        exec_pow_4quads_uniform_host(regs, dst, src, y, active);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if all_quads_live(active) {
            exec_pow_log2_4quads(regs, dst, src, y);
            exec_pow_exp2_4quads(regs, dst, y);
        } else {
            let ys = Lane4::splat_f32(y);
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let x = regs.get_q4(src, q as u8);
                    pow_quad(regs, dst, q as u8, x, ys);
                }
            });
        }
    }
}

/// Four quads of `pow` with per-quad exponent quads in `ev`.
#[inline(never)]
pub(super) fn exec_pow_4quads_exp<R: RegFile>(
    regs: &mut R,
    dst: u16,
    src: u16,
    ev: &Lane16,
    active: &Lane16,
) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            let x = regs.get_q4(src, q as u8);
            pow_quad(regs, dst, q as u8, x, ev.0[q]);
        }
    });
}

/// One register of `pow` over all live quads: a uniform positive exponent splats once and
/// skips the zero-exponent select, other exponents use each quad's own exponent.
#[inline(never)]
pub(super) fn exec_pow_4quads<R: RegFile>(
    regs: &mut R,
    dst: u16,
    src: u16,
    exp: u16,
    active: &Lane16,
) {
    let ev = regs.rd(exp);
    if let Some(y) = uniform_positive_lane16(ev) {
        exec_pow_4quads_uniform(regs, dst, src, y, active);
    } else {
        exec_pow_4quads_exp(regs, dst, src, &ev, active);
    }
}

/// The heavy binary transcendentals, outlined for the same reason as the unary ones. `pow`
/// runs all four quads in one outlined helper; `atan2` keeps one single-quad helper per quad.
#[inline(never)]
pub(super) fn exec_binary_transcendental<R: RegFile>(
    regs: &mut R,
    dst: u16,
    a: u16,
    b: u16,
    is_pow: bool,
    active: &Lane16,
) {
    if is_pow {
        exec_pow_4quads(regs, dst, a, b, active);
        return;
    }
    for_quads!(q, {
        if active.0[q].mask_any() {
            let (av, bv) = (regs.get_q4(a, q as u8), regs.get_q4(b, q as u8));
            atan2_quad(regs, dst, q as u8, av, bv);
        }
    });
}

/// One `BitOp` over one quad on the host, matching `int_binop`'s float-encoded integer model.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn bit_bin_lane4_scalar(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        0 => a.int_binop(b, |p, q| p & q),
        1 => a.int_binop(b, |p, q| p | q),
        2 => a.int_binop(b, |p, q| p ^ q),
        3 => a.int_binop(b, |p, q| p << (q & 31)),
        4 => a.int_binop(b, |p, q| p >> (q & 31)),
        _ => a.int_binop(b, |p, q| ((p as u32) >> ((q as u32) & 31)) as i32),
    }
}

/// Converts four float-encoded integer lanes to `i32x4` bit patterns matching `int_bits`:
/// finite lanes truncate through `i64` and keep the low 32 bits; non-finite lanes are `0`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn int_bits_lane4_v128(v: v128) -> v128 {
    let in_range = v128_and(
        f32x4_ge(v, f32x4_splat(-2147483648.0)),
        f32x4_lt(v, f32x4_splat(2147483648.0)),
    );
    if i8x16_bitmask(in_range) == 0xffff {
        return trunc_i32_bounded_v128(v);
    }
    // Finite lanes keep the low 32 bits of their truncated magnitude, then take the sign.
    let absv = f32x4_abs(v);
    let q = f32x4_trunc(f32x4_mul(absv, f32x4_splat(f32::from_bits(0x2f80_0000))));
    let r = f32x4_sub(absv, f32x4_mul(q, f32x4_splat(4294967296.0)));
    let half = f32x4_ge(r, f32x4_splat(2147483648.0));
    let shifted = f32x4_sub(r, v128_and(half, f32x4_splat(2147483648.0)));
    let bits = v128_or(
        trunc_i32_bounded_v128(shifted),
        v128_and(half, i32x4_splat(i32::MIN)),
    );
    let neg = f32x4_lt(v, f32x4_splat(0.0));
    let signed = Lane4::select(
        Lane4(neg),
        Lane4(i32x4_sub(i32x4_splat(0), bits)),
        Lane4(bits),
    )
    .0;
    // `as i64` saturates at `+-2^63`, whose low 32 bits are `-1` and `0`.
    let huge = f32x4_ge(absv, f32x4_splat(f32::from_bits(0x5f00_0000)));
    let huge_bits = v128_xor(i32x4_splat(-1), neg);
    let clamped = Lane4::select(Lane4(huge), Lane4(huge_bits), Lane4(signed)).0;
    let finite = f32x4_lt(absv, f32x4_splat(f32::INFINITY));
    Lane4::select(Lane4(finite), Lane4(clamped), Lane4(i32x4_splat(0))).0
}

/// One `BitOp` over one quad in `i32x4`: bitwise ops use one SIMD instruction and a uniform
/// shift uses one SIMD shift; varying shift counts use per-lane scalar shifts.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bit_bin_lane4(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    let ai = int_bits_lane4_v128(a.0);
    let bi = int_bits_lane4_v128(b.0);
    let bits = match op {
        0 => v128_and(ai, bi),
        1 => v128_or(ai, bi),
        2 => v128_xor(ai, bi),
        3 | 4 | _ => {
            let shift = v128_and(bi, i32x4_splat(31));
            let first = i32x4_shuffle::<0, 0, 0, 0>(shift, shift);
            if i8x16_bitmask(i32x4_eq(shift, first)) == 0xffff {
                let amount = (i32x4_extract_lane::<0>(shift) as u32) & 31;
                match op {
                    3 => i32x4_shl(ai, amount),
                    4 => i32x4_shr(ai, amount),
                    _ => u32x4_shr(ai, amount),
                }
            } else {
                let sh = |x: i32, y: i32| match op {
                    3 => x << (y & 31),
                    4 => x >> (y & 31),
                    _ => ((x as u32) >> ((y as u32) & 31)) as i32,
                };
                let r = i32x4(
                    sh(i32x4_extract_lane::<0>(ai), i32x4_extract_lane::<0>(bi)),
                    sh(i32x4_extract_lane::<1>(ai), i32x4_extract_lane::<1>(bi)),
                    sh(i32x4_extract_lane::<2>(ai), i32x4_extract_lane::<2>(bi)),
                    sh(i32x4_extract_lane::<3>(ai), i32x4_extract_lane::<3>(bi)),
                );
                return Lane4(f32x4_convert_i32x4(r));
            }
        }
    };
    Lane4(f32x4_convert_i32x4(bits))
}

/// Host `BitOp` over one quad; see the wasm `i32x4` form above.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn bit_bin_lane4(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    bit_bin_lane4_scalar(op, a, b)
}

/// One `BitOp` over one quad, matching `int_binop`'s float-encoded integer model.
#[inline(never)]
fn bit_bin_quad(regs: &mut [Lane16], op: u8, dst: u16, a: u16, b: u16, q: usize) {
    let av = rd_lane4(regs, a, q);
    let bv = rd_lane4(regs, b, q);
    wr_lane4(regs, dst, q, bit_bin_lane4(op, av, bv));
}

/// One `BitOp` over all four quads of two registers, for the packed interpreter.
pub(super) fn bit_bin_lanes(op: u8, a: Lane16, b: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    for_quads!(q, {
        out.0[q] = bit_bin_lane4(op, a.0[q], b.0[q]);
    });
    out
}

/// Integer bitwise ALU over float-encoded lanes, outlined to keep the dispatch loop small.
#[cold]
#[inline(never)]
pub(super) fn exec_bit_bin(regs: &mut [Lane16], op: u8, dst: u16, a: u16, b: u16) {
    for_quads!(q, {
        bit_bin_quad(regs, op, dst, a, b, q);
    });
}

/// One quad of a `BitUnOp` over the 32 bits of an integer lane, matching `int_binop`'s
/// `f32 -> i32` model. Outlined with GPR-half inputs and an xmm1 return, so the four calls in
/// `exec_bit_un` keep no vector live across a call.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn bit_un_lane(op: u32, lo: u64, hi: u64) -> Lane4 {
    let l = lane4_from_halves(lo, hi);
    let op = match op {
        0 => BitUnOp::BitCount,
        1 => BitUnOp::FindLsb,
        2 => BitUnOp::FindMsb,
        3 => BitUnOp::FindMsbU,
        _ => BitUnOp::BitfieldReverse,
    };
    l.int_binop(l, |p, _| match op {
        BitUnOp::BitCount => p.count_ones() as i32,
        BitUnOp::FindLsb => {
            if p == 0 {
                -1
            } else {
                p.trailing_zeros() as i32
            }
        }
        // GLES 3.00: -1 for 0 and -1, else the top one bit of a positive value or the top
        // zero bit of a negative one. The frontend only emits this for signed ints.
        BitUnOp::FindMsb => {
            if p == 0 {
                -1
            } else if p > 0 {
                31 - p.leading_zeros() as i32
            } else {
                31 - (!p).leading_zeros() as i32
            }
        }
        // GLES 3.00 `findMSB` on a `uint`: the top set bit of the 32-bit pattern, `-1` for 0.
        BitUnOp::FindMsbU => {
            let u = p as u32;
            if u == 0 {
                -1
            } else {
                31 - u.leading_zeros() as i32
            }
        }
        BitUnOp::BitfieldReverse => p.reverse_bits(),
    })
}

/// `f32 -> i64 -> i32`, the integer-lane model `math::int_bits` uses (non-finite lanes are 0).
#[inline(always)]
fn int_lane(v: f32) -> i32 {
    if v.is_finite() {
        (v as i64) as i32
    } else {
        0
    }
}

/// GLES 3.00 `bitfieldExtract` on one lane. An out-of-range `offset`/`bits` is undefined in the
/// spec, so this returns `0` there instead of shifting by more than 31.
fn bitfield_extract_lane(val: f32, offset: i32, bits: i32, signed: bool) -> f32 {
    if bits <= 0 || offset < 0 || i64::from(offset) + i64::from(bits) > 32 {
        return 0.0;
    }
    let mask = if bits == 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    let field = ((int_lane(val) as u32) >> offset) & mask;
    if signed {
        let shift = 32 - bits;
        (((field << shift) as i32) >> shift) as f32
    } else {
        (field as i32) as f32
    }
}

/// GLES 3.00 `bitfieldInsert` on one lane. An out-of-range `offset`/`bits` returns `base`.
fn bitfield_insert_lane(base: f32, insert: f32, offset: i32, bits: i32) -> f32 {
    if bits <= 0 || offset < 0 || i64::from(offset) + i64::from(bits) > 32 {
        return base;
    }
    let field = if bits == 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    let mask = field << offset;
    let b = int_lane(base) as u32;
    let i = (int_lane(insert) as u32) << offset;
    ((b & !mask) | (i & mask)) as i32 as f32
}

/// One whole-register bit intrinsic over every lane.
#[inline(never)]
pub(super) fn exec_bit_un(regs: &mut [Lane16], op: BitUnOp, dst: u16, src: u16) {
    let code = op as u32;
    for_quads!(q, {
        let v = rd_lane4(regs, src, q);
        let (lo, hi) = lane4_halves(v);
        wr_lane4(regs, dst, q, bit_un_lane(code, lo, hi));
    });
}

/// One quad of a raw 32-bit `IntBinOp` over lane bit patterns.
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

/// Raw 32-bit integer ALU over every lane, outlined to keep the dispatch loop small.
#[inline(never)]
pub(super) fn exec_int_bin<R: RegFile>(regs: &mut R, op: IntBinOp, dst: u16, a: u16, b: u16) {
    for_quads!(q, {
        let av = regs.get_q4(a, q as u8);
        let bv = regs.get_q4(b, q as u8);
        regs.set_q4(dst, q as u8, int_bin_lane4(op, av, bv));
    });
}

/// One quad of a raw 32-bit `IntUnOp` and its conversions.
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

/// Raw 32-bit integer unary ALU and conversions over every lane.
#[inline(never)]
pub(super) fn exec_int_un<R: RegFile>(regs: &mut R, op: IntUnOp, dst: u16, src: u16) {
    for_quads!(q, {
        let v = regs.get_q4(src, q as u8);
        regs.set_q4(dst, q as u8, int_un_lane4(op, v));
    });
}

/// `bitfieldExtract`/`bitfieldInsert` over every lane; the offset and bits are scalar registers.
#[inline(never)]
pub(super) fn exec_bitfield(regs: &mut [Lane16], op: Op) {
    match op {
        Op::BitfieldExtract {
            dst,
            val,
            offset,
            bits,
            signed,
        } => {
            let (offset, bits) = (
                int_lane(rd(regs, offset).to_array()[0]),
                int_lane(rd(regs, bits).to_array()[0]),
            );
            let vals = rd(regs, val).to_array();
            let mut out = [0.0f32; 16];
            for (lane, value) in out.iter_mut().enumerate() {
                *value = bitfield_extract_lane(vals[lane], offset, bits, signed);
            }
            wr(regs, dst, Lane16::from_array(out));
        }
        Op::BitfieldInsert {
            dst,
            base,
            insert,
            offset,
            bits,
        } => {
            let (offset, bits) = (
                int_lane(rd(regs, offset).to_array()[0]),
                int_lane(rd(regs, bits).to_array()[0]),
            );
            let bases = rd(regs, base).to_array();
            let inserts = rd(regs, insert).to_array();
            let mut out = [0.0f32; 16];
            for lane in 0..16usize {
                out[lane] = bitfield_insert_lane(bases[lane], inserts[lane], offset, bits);
            }
            wr(regs, dst, Lane16::from_array(out));
        }
        _ => {}
    }
}

/// One `BitCast` lane. An integer register holds a whole `f32`, so its bits round-trip through
/// the same `f32 -> i64 -> i32` model as `int_binop`; a float's bits come from `to_bits`.
#[inline(always)]
pub(super) fn bit_cast_lane(l: Lane4, kind: BitCast) -> Lane4 {
    let v = l.to_f32s();
    let cast = |x: f32| match kind {
        BitCast::FloatToInt => (x.to_bits() as i32) as f32,
        BitCast::FloatToUint => x.to_bits() as f32,
        // A non-finite integer lane becomes 0 rather than a saturated bit pattern.
        BitCast::ToFloat => f32::from_bits(if x.is_finite() { (x as i64) as u32 } else { 0 }),
    };
    Lane4::from_f32s(cast(v[0]), cast(v[1]), cast(v[2]), cast(v[3]))
}

/// One lane-selected write, shared by every masked ALU form.
#[inline(always)]
fn masked_write(regs: &mut [Lane16], dst: u16, v: Lane16, active: &Lane16, all_active: bool) {
    let old = rd(regs, dst);
    wr(
        regs,
        dst,
        if all_active {
            v
        } else {
            Lane16::select(*active, v, old)
        },
    );
}

/// Masked ALU writes, outlined: a lane-varying `if` is common enough to keep this on the hot
/// path, but its extra `select` still costs more than a plain write.
#[inline(never)]
pub(super) fn exec_masked_alu(regs: &mut [Lane16], op: Op, active: &Lane16, all_active: bool) {
    match op {
        Op::MaskedSub { dst, a, b } => {
            let v = rd(regs, a).sub(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMul { dst, a, b } => {
            let v = rd(regs, a).mul(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMulAdd { dst, a, b, c } => {
            let v = rd(regs, a).mul_add(rd(regs, b), rd(regs, c));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMov { dst, src } => {
            let v = rd(regs, src);
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedAdd { dst, a, b } => {
            let v = rd(regs, a).add(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedClearIf { dst, cond } => {
            let mask = active.and(mask_from_nonzero(rd(regs, cond)));
            let old = rd(regs, dst);
            wr(regs, dst, old.andnot(mask));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge_bases() -> [f32; 16] {
        [
            0.0,
            -0.0,
            1.0,
            -1.0,
            2.0,
            0.5,
            1e-30,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            0.25,
            3.5,
            -2.0,
            1e30,
        ]
    }

    #[test]
    fn pow_positive_uniform_matches_lane_pow_bit_for_bit() {
        let bases = edge_bases();
        let exps = [
            0.454_545_44,
            1.0,
            2.2,
            0.5,
            32.0,
            5.0,
            f32::INFINITY,
            1e-30,
            0.000_1,
        ];
        for y in exps {
            let ys = Lane4::splat_f32(y);
            for chunk in bases.chunks_exact(4) {
                let x = Lane4::from_f32s(chunk[0], chunk[1], chunk[2], chunk[3]);
                assert_eq!(
                    pow_positive_uniform_lane4(x, ys).to_bits(),
                    x.pow(ys).to_bits(),
                    "base {chunk:?} exp {y}"
                );
            }
            let mut seed = 0x1234_5678u32;
            for _ in 0..512 {
                let mut next = || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f32::from_bits(seed)
                };
                let x = Lane4::from_f32s(next(), next(), next(), next());
                assert_eq!(
                    pow_positive_uniform_lane4(x, ys).to_bits(),
                    x.pow(ys).to_bits(),
                    "random base {x:?} exp {y}"
                );
            }
        }
    }

    #[test]
    fn uniform_positive_lane16_accepts_only_one_positive_splat() {
        let positive = uniform_positive_lane16(Lane16::splat_f32(0.454_545_44)).expect("positive");
        assert_eq!(positive.to_bits(), 0.454_545_44f32.to_bits());
        assert!(uniform_positive_lane16(Lane16::splat_f32(f32::INFINITY)).is_none());
        assert!(uniform_positive_lane16(Lane16::splat_f32(0.0)).is_none());
        assert!(uniform_positive_lane16(Lane16::splat_f32(-0.0)).is_none());
        assert!(uniform_positive_lane16(Lane16::splat_f32(-2.0)).is_none());
        assert!(uniform_positive_lane16(Lane16::splat_f32(f32::NAN)).is_none());
        let mut mixed_vals = [1.5f32; 16];
        mixed_vals[15] = 1.500_000_1;
        assert!(uniform_positive_lane16(Lane16::from_array(mixed_vals)).is_none());
    }

    #[test]
    fn pow_4quads_all_live_uniform_matches_lane_pow() {
        let src = Lane16::from_array(edge_bases());
        for y in [0.454_545_44, 1.0, 2.2, 0.5, 32.0, 5.0, 0.000_1] {
            let mut regs = [Lane16::zero(); 4];
            regs[0] = src;
            regs[2] = Lane16::splat_f32(y);
            exec_pow_4quads(
                &mut super::super::SliceRegs(&mut regs),
                1,
                0,
                2,
                &Lane16::all_ones(),
            );
            let got = regs[1];
            for q in 0..4usize {
                let want = src.0[q].pow(Lane4::splat_f32(y));
                assert_eq!(got.0[q].to_bits(), want.to_bits(), "exp {y} quad {q}");
            }
        }
        let mut seed = 0x9e37_79b9u32;
        for _ in 0..64 {
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                f32::from_bits(seed)
            };
            let src = Lane16::from_array(core::array::from_fn(|_| next()));
            let y = 0.454_545_44f32;
            let mut regs = [Lane16::zero(); 4];
            regs[0] = src;
            regs[2] = Lane16::splat_f32(y);
            exec_pow_4quads(
                &mut super::super::SliceRegs(&mut regs),
                1,
                0,
                2,
                &Lane16::all_ones(),
            );
            for q in 0..4usize {
                let want = src.0[q].pow(Lane4::splat_f32(y));
                assert_eq!(regs[1].0[q].to_bits(), want.to_bits(), "random quad {q}");
            }
        }
    }

    #[test]
    fn pow_4quads_matches_lane_pow_and_keeps_dead_quads() {
        let bases = edge_bases();
        let src = Lane16::from_array(bases);
        let old = Lane16::splat_f32(-7.25);
        let exp_quads = Lane16::from_array([
            0.5,
            1.5,
            2.0,
            3.0,
            0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            4.0,
            0.25,
            10.0,
            0.75,
            0.0,
            0.0,
            0.0,
            0.0,
        ]);
        let active = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::mask_from_bools([false, true, false, true]),
        ]);
        let mut regs = [Lane16::zero(); 8];
        regs[0] = src;
        regs[2] = exp_quads;
        regs[1] = old;
        exec_pow_4quads(&mut super::super::SliceRegs(&mut regs), 1, 0, 2, &active);
        let got = regs[1];
        for q in 0..4usize {
            let live = active.0[q].mask_any();
            let want = if live {
                src.0[q].pow(exp_quads.0[q])
            } else {
                old.0[q]
            };
            assert_eq!(got.0[q].to_bits(), want.to_bits(), "quad {q}");
        }

        let mut regs = [Lane16::zero(); 8];
        regs[0] = src;
        regs[2] = Lane16::splat_f32(0.454_545_44);
        regs[1] = old;
        exec_pow_4quads(&mut super::super::SliceRegs(&mut regs), 1, 0, 2, &active);
        let got = regs[1];
        for q in 0..4usize {
            let live = active.0[q].mask_any();
            let want = if live {
                src.0[q].pow(Lane4::splat_f32(0.454_545_44))
            } else {
                old.0[q]
            };
            assert_eq!(got.0[q].to_bits(), want.to_bits(), "uniform quad {q}");
        }
    }
}
