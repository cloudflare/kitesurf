// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    exec_arg_dot3_general, exec_reduce_dot3, exec_unary_transcendental, FastRegs, RegFile,
    FAST_REG_CAP, SELF_SEED_SCORE,
};
use super::FastOp;
use crate::math::{Lane16, Lane4};
use crate::shader::ir::CmpOp;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_abs, f32x4_add, f32x4_floor, f32x4_le, f32x4_mul, f32x4_nearest, f32x4_splat, f32x4_sub,
    i32x4_shl, v128, v128_xor,
};
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
use core::arch::wasm32::{f32x4_relaxed_madd, f32x4_relaxed_min};
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
use core::arch::wasm32::f32x4_pmin;

/// A comparison tag byte back to `CmpOp`.
#[inline(always)]
pub(in crate::shader::vm) fn cmp_from(v: u8) -> CmpOp {
    match v {
        0 => CmpOp::Lt,
        1 => CmpOp::Le,
        2 => CmpOp::Gt,
        3 => CmpOp::Ge,
        4 => CmpOp::Eq,
        _ => CmpOp::Ne,
    }
}

/// A comparison tag byte straight to its lane mask, without the intermediate `CmpOp`.
#[inline(always)]
pub(super) fn cmp_mask_byte(code: u8, a: Lane16, b: Lane16) -> Lane16 {
    match code {
        0 => a.lt(b),
        1 => a.le(b),
        2 => a.gt(b),
        3 => a.ge(b),
        4 => a.eq(b),
        _ => a.ne(b),
    }
}

/// `a0*b0 + a1*b1 + a2*b2` as three independent multiplies and two adds: `mul + add + add` is a
/// 10-cycle critical path where the three-deep chain `a2.mul_add(b2, a1.mul_add(b1, a0.mul(b0)))`
/// is 12 and serialised every dot in a `6 ArgDot3 + 1 ReduceDot3` loop. The original
/// `(a0*b0 + a1*b1) + a2*b2` association keeps results bit-identical to the unfused build.
#[inline(always)]
pub(super) fn dot3(a0: Lane4, b0: Lane4, a1: Lane4, b1: Lane4, a2: Lane4, b2: Lane4) -> Lane4 {
    a0.mul(b0).add(a1.mul(b1)).add(a2.mul(b2))
}

/// One-lane twin of `dot3` for the scalar uniform span.
#[inline(always)]
pub(super) fn dot3_1(a0: f32, b0: f32, a1: f32, b1: f32, a2: f32, b2: f32) -> f32 {
    (a0 * b0 + a1 * b1) + a2 * b2
}

/// True when the `dst_len` destination slots avoid `dir..dir + 3` and `base..base + cand_len`,
/// using the byte-wrapping register offsets the fixed file truncates to.
pub(super) fn dot3_disjoint(dst: u8, dir: u8, base: u8, dst_len: u8, cand_len: u8) -> bool {
    let hit = |start: u8, len: u8| {
        (0..dst_len).any(|k| (0..len).any(|j| dst.wrapping_add(k) == start.wrapping_add(j)))
    };
    !hit(dir, 3) && !hit(base, cand_len)
}

/// One `ArgDot3` quad with exactly four candidates and an already-loaded direction. `BARRIER`
/// keeps the seed/select stores that order the candidates in `arg_dot3_quad4`; the fused
/// `ArgDot3VecFmsub2` path stores its own results and skips them.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad4_dir<const BARRIER: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    dx: Lane4,
    dy: Lane4,
    dz: Lane4,
    b0: usize,
    b1: usize,
    b2: usize,
    o0: usize,
    base: u8,
    q: usize,
) -> (Lane4, Lane4, Lane4) {
    let mut bx = regs[b0].0[q];
    let mut by = regs[b1].0[q];
    let mut bz = regs[b2].0[q];
    let mut best = dot3(dx, bx, dy, by, dz, bz);
    // Store the seed score into the (disjoint) destination: the store depends on `best` and
    // orders the first candidate's loads after it, so the two dots are not live together.
    if BARRIER {
        regs[o0].0[q] = best;
    }
    macro_rules! step {
        ($off:expr, $last:expr) => {{
            let c0 = usize::from(base.wrapping_add($off));
            let c1 = usize::from(base.wrapping_add($off).wrapping_add(1));
            let c2 = usize::from(base.wrapping_add($off).wrapping_add(2));
            let (cx, cy, cz) = (regs[c0].0[q], regs[c1].0[q], regs[c2].0[q]);
            let dot = dot3(dx, cx, dy, cy, dz, cz);
            let m = dot.gt(best);
            bx = Lane4::select(m, cx, bx);
            by = Lane4::select(m, cy, by);
            bz = Lane4::select(m, cz, bz);
            if !$last {
                // `select(m, dot, best)` equals `best.max(dot)` bit for bit, including NaN and
                // ties.
                best = Lane4::select(m, dot, best);
                // One store depending on all three selects keeps them in this step.
                if BARRIER {
                    regs[o0].0[q] = bx.xor(by).xor(bz);
                }
            }
        }};
    }
    step!(3u8, false);
    step!(6u8, false);
    step!(9u8, true);
    let _ = best;
    (bx, by, bz)
}

/// One `ArgDot3` quad with exactly four candidates: `base` and `base + 3/6/9`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad4(
    regs: &mut [Lane16; FAST_REG_CAP],
    d0: usize,
    d1: usize,
    d2: usize,
    b0: usize,
    b1: usize,
    b2: usize,
    o0: usize,
    base: u8,
    q: usize,
) -> (Lane4, Lane4, Lane4) {
    let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
    arg_dot3_quad4_dir::<true>(regs, dx, dy, dz, b0, b1, b2, o0, base, q)
}

/// Hot self-seeded `ArgDot3` (`score == SELF_SEED_SCORE`, `cmp == Gt`) with four candidates:
/// the inner scan is unrolled and each step selects on `dot > best`. A dead quad keeps its old
/// lanes exactly as the general body skips it; only a count other than four uses that body.
#[inline(always)]
fn arg_dot3_quads(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    let (d0, d1, d2) = (
        usize::from(dir),
        usize::from(dir.wrapping_add(1)),
        usize::from(dir.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    macro_rules! quad_fast {
        ($q:expr) => {{
            let q = $q;
            let (bx, by, bz) = arg_dot3_quad4(regs, d0, d1, d2, b0, b1, b2, o0, base, q);
            regs[o0].0[q] = bx;
            regs[o1].0[q] = by;
            regs[o2].0[q] = bz;
        }};
    }
    if all_active {
        quad_fast!(0);
        quad_fast!(1);
        quad_fast!(2);
        quad_fast!(3);
        return;
    }
    if active.0[0].mask_any() {
        quad_fast!(0);
    }
    if active.0[1].mask_any() {
        quad_fast!(1);
    }
    if active.0[2].mask_any() {
        quad_fast!(2);
    }
    if active.0[3].mask_any() {
        quad_fast!(3);
    }
}

/// Picks `min(acc, dot)` or `max(acc, dot)` with the same NaN/tie rule as `Lane4::min`/`max`.
#[inline(always)]
fn reduce_pick<const IS_MIN: bool>(acc: Lane4, dot: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if IS_MIN {
            acc.min(dot)
        } else {
            acc.max(dot)
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let m = if IS_MIN { dot.lt(acc) } else { dot.gt(acc) };
        Lane4::select(m, dot, acc)
    }
}

/// One `ReduceDot3` quad with exactly four candidates.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_quad4<const IS_MIN: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    d0: usize,
    d1: usize,
    d2: usize,
    b0: usize,
    b1: usize,
    b2: usize,
    out: usize,
    base: u8,
    q: usize,
) -> Lane4 {
    let (x, y, z) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
    let mut acc = dot3(x, regs[b0].0[q], y, regs[b1].0[q], z, regs[b2].0[q]);
    macro_rules! step {
        ($off:expr, $store:expr) => {{
            let c0 = usize::from(base.wrapping_add($off));
            let c1 = usize::from(base.wrapping_add($off).wrapping_add(1));
            let c2 = usize::from(base.wrapping_add($off).wrapping_add(2));
            let dot = dot3(x, regs[c0].0[q], y, regs[c1].0[q], z, regs[c2].0[q]);
            acc = reduce_pick::<IS_MIN>(acc, dot);
            if $store {
                regs[out].0[q] = acc;
            }
        }};
    }
    step!(3u8, true);
    step!(6u8, true);
    step!(9u8, false);
    acc
}

/// Outlined `ReduceDot3` with four candidates: every quad is scanned and a dead quad selects its
/// old value back. Other counts use the general body.
#[inline(always)]
fn reduce_dot3_quads<const IS_MIN: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    let (d0, d1, d2) = (
        usize::from(dir),
        usize::from(dir.wrapping_add(1)),
        usize::from(dir.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let out = usize::from(dst);
    macro_rules! quad_fast {
        ($q:expr) => {{
            let q = $q;
            let acc = reduce_dot3_quad4::<IS_MIN>(regs, d0, d1, d2, b0, b1, b2, out, base, q);
            regs[out].0[q] = acc;
        }};
    }
    if all_active {
        quad_fast!(0);
        quad_fast!(1);
        quad_fast!(2);
        quad_fast!(3);
        return;
    }
    if active.0[0].mask_any() {
        quad_fast!(0);
    }
    if active.0[1].mask_any() {
        quad_fast!(1);
    }
    if active.0[2].mask_any() {
        quad_fast!(2);
    }
    if active.0[3].mask_any() {
        quad_fast!(3);
    }
}

/// The four-candidate self-seeded `ArgDot3` scan, shared by plain `ArgDot3` and
/// `ArgDot3VecFmsub` so the latter skips the eligibility tests and the wide fallback.
#[inline(never)]
pub(super) fn exec_arg_dot3_quads_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    arg_dot3_quads(regs, active, all_active, dst, dir, base);
}

/// `Mul` followed by `Fract`, outlined so `run` carries neither the fract cap constant nor the
/// multiply's temporaries across its dispatch table.
#[inline(never)]
pub(super) fn exec_mul_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let m = regs[usize::from(op.b())].mul(regs[usize::from(op.c())]);
    regs[usize::from(op.a())] = m;
    regs[usize::from(op.d())] = m.fract();
}

/// The non-sine `MulAdd + UnaryMath + Mul + Fract` chain, outlined so `run` carries neither the
/// unary dispatch nor the fract cap constant.
#[inline(never)]
pub(super) fn exec_mul_add_unary_mul_fract_other_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    code: u8,
) {
    let mut regs = FastRegs(regs);
    let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
    regs.wr(op.ra(), v);
    exec_unary_transcendental(
        &mut regs,
        code,
        u16::from(op.e()),
        u16::from(op.a()),
        active,
    );
    let m = regs.rd(op.re()).mul(regs.rd(u16::from(op.imm() as u8)));
    regs.wr(op.ra(), m);
    regs.wr(op.re(), m.fract());
}

/// Test reference for `sin_fast_v128`'s polynomial: `Lane4::sin` already picks that arm under the
/// same `+-65_536` bound, so the VM calls `Lane4::sin` directly.
#[cfg(test)]
#[inline(always)]
pub(in crate::shader::vm) fn sin_fast_lane4(x: Lane4) -> Lane4 {
    const FRAC_1_PI: f32 = core::f32::consts::FRAC_1_PI;
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    let inv_pi = Lane4::splat_f32(FRAC_1_PI);
    let pi_1 = Lane4::splat_f32(PI_1);
    let pi_2 = Lane4::splat_f32(PI_2);
    let pi_3 = Lane4::splat_f32(PI_3);
    let c1 = Lane4::splat_f32(C1);
    let c3 = Lane4::splat_f32(C3);
    let c5 = Lane4::splat_f32(C5);
    let c7 = Lane4::splat_f32(C7);
    let zero = Lane4::splat_f32(0.0);
    let k = x.mul(inv_pi).round().add(zero);
    let mut r = x.sub(k.mul(pi_1));
    r = r.sub(k.mul(pi_2));
    r = r.sub(k.mul(pi_3));
    let r2 = r.mul(r);
    let r4 = r2.mul(r2);
    let p = r4.mul_add(c7.mul_add(r2, c5), c3.mul_add(r2, c1));
    let y = r.mul(p);
    // The sign flip is bit 0 of `k`: `k - 2 * round(k / 2)` is 0 or +-1, and `neg` flips it.
    let odd = k
        .sub(
            k.mul(Lane4::splat_f32(0.5))
                .round()
                .mul(Lane4::splat_f32(2.0)),
        )
        .ne(zero);
    Lane4::select(odd, y.neg(), y)
}

/// `a * b + c` with the same rounding as `math::madd` on this target.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_madd(a: v128, b: v128, c: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        f32x4_relaxed_madd(a, b, c)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        f32x4_add(f32x4_mul(a, b), c)
    }
}

/// Fast-range `sin` polynomial for one quad, bit-identical to `math`'s wasm `sin_fast_v128`,
/// with the splatted constants passed in so callers share one materialization across quads.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sin_fast_v128_with(
    x: v128,
    inv_pi: v128,
    zero: v128,
    pi_1: v128,
    pi_2: v128,
    pi_3: v128,
    c1: v128,
    c3: v128,
    c5: v128,
    c7: v128,
) -> v128 {
    let k = f32x4_add(f32x4_nearest(f32x4_mul(x, inv_pi)), zero);
    let mut r = f32x4_sub(x, f32x4_mul(k, pi_1));
    r = f32x4_sub(r, f32x4_mul(k, pi_2));
    r = f32x4_sub(r, f32x4_mul(k, pi_3));
    let sign = i32x4_shl(trunc_i32_bounded_v128(k), 31);
    let r = v128_xor(r, sign);
    let r2 = f32x4_mul(r, r);
    let r4 = f32x4_mul(r2, r2);
    let p = sin_madd(r4, sin_madd(c7, r2, c5), sin_madd(c3, r2, c1));
    f32x4_mul(r, p)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_quad_fast_mask(x: v128, limit: v128) -> Lane4 {
    Lane4(f32x4_le(f32x4_abs(x), limit))
}

/// Slow `sin` for one quad outside the polynomial range, outlined with a register-width signature
/// so the hot caller needs no shadow-stack slot for a by-value `Lane16` argument.
#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
#[allow(improper_ctypes_definitions)]
#[cold]
#[inline(never)]
extern "C" fn sin_quad_exact(q: v128) -> v128 {
    Lane4::sin(Lane4(q)).0
}

/// Fast-range test over all four quads, shared by the whole-register sine paths.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_lane16_in_fast_range(v: Lane16) -> bool {
    let [q0, q1, q2, q3] = [v.0[0].0, v.0[1].0, v.0[2].0, v.0[3].0];
    let limit = f32x4_splat(65_536.0);
    sin_quad_fast_mask(q0, limit)
        .and(sin_quad_fast_mask(q1, limit))
        .and(sin_quad_fast_mask(q2, limit).and(sin_quad_fast_mask(q3, limit)))
        .mask_all()
}

/// A runtime `+-0.0` derived from the op tag's sign bit. Adding it to a finite nonzero
/// coefficient keeps its bits exact while stopping Binaryen from folding the coefficient into a
/// `v128.const` per quad, which V8 rematerializes on every use instead of sharing one splat.
#[inline(always)]
fn op_signed_zero(op: FastOp) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        f32::from_bits((u32::from(op.tag()) << 24) & 0x8000_0000)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = op;
        0.0
    }
}

/// GLSL `fract` over all four quads, sharing one cap splat across quads and matching
/// `Lane4::fract`'s NaN-preserving bound exactly.
#[inline(always)]
fn fract_lane16_with_cap(m: Lane16, zero_f32: f32) -> Lane16 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let cap = f32x4_splat(f32::from_bits(0x3F7F_FFFF) + zero_f32);
        let frac = |x: v128| -> v128 {
            let d = f32x4_sub(x, f32x4_floor(x));
            #[cfg(target_feature = "relaxed-simd")]
            {
                f32x4_relaxed_min(cap, d)
            }
            #[cfg(not(target_feature = "relaxed-simd"))]
            {
                f32x4_pmin(d, cap)
            }
        };
        Lane16([
            Lane4(frac(m.0[0].0)),
            Lane4(frac(m.0[1].0)),
            Lane4(frac(m.0[2].0)),
            Lane4(frac(m.0[3].0)),
        ])
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = zero_f32;
        m.fract()
    }
}

/// In-range sine polynomial for all four quads, sharing one materialization of its constants.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_lane16_poly_fast(v: Lane16, zero_f32: f32) -> Lane16 {
    let [q0, q1, q2, q3] = [v.0[0].0, v.0[1].0, v.0[2].0, v.0[3].0];
    let z = zero_f32;
    let inv_pi = f32x4_splat(core::f32::consts::FRAC_1_PI + z);
    let zero = f32x4_splat(0.0);
    let pi_1 = f32x4_splat(3.140_625 + z);
    let pi_2 = f32x4_splat(0.000_961_303_7 + z);
    let pi_3 = f32x4_splat(6.349_878_8e-6 + z);
    let c1 = f32x4_splat(0.999_999_2 + z);
    let c3 = f32x4_splat(-0.166_656_76 + z);
    let c5 = f32x4_splat(0.008_313_191 + z);
    let c7 = f32x4_splat(-0.000_185_225_39 + z);
    Lane16([
        Lane4(sin_fast_v128_with(
            q0, inv_pi, zero, pi_1, pi_2, pi_3, c1, c3, c5, c7,
        )),
        Lane4(sin_fast_v128_with(
            q1, inv_pi, zero, pi_1, pi_2, pi_3, c1, c3, c5, c7,
        )),
        Lane4(sin_fast_v128_with(
            q2, inv_pi, zero, pi_1, pi_2, pi_3, c1, c3, c5, c7,
        )),
        Lane4(sin_fast_v128_with(
            q3, inv_pi, zero, pi_1, pi_2, pi_3, c1, c3, c5, c7,
        )),
    ])
}

/// Portable fast-range test: every lane is in range off wasm SIMD.
#[inline(always)]
fn sin_lane16_fast_range(v: Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        sin_lane16_in_fast_range(v)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = v;
        true
    }
}

/// Portable in-range sine polynomial for the hot callers.
#[inline(always)]
fn sin_lane16_poly(v: Lane16, zero_f32: f32) -> Lane16 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        sin_lane16_poly_fast(v, zero_f32)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = zero_f32;
        v.sin()
    }
}

/// `sin` of a whole 16-lane register: checks all four quads once so the fast polynomial shares
/// one materialization of its constants, falling back to `Lane4::sin` per quad outside the range.
#[cfg(test)]
#[inline(always)]
pub(in crate::shader::vm) fn sin_lane16_fast(v: Lane16) -> Lane16 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if sin_lane16_in_fast_range(v) {
            return sin_lane16_poly_fast(v, 0.0);
        }
        return Lane16([
            Lane4(sin_quad_exact(v.0[0].0)),
            Lane4(sin_quad_exact(v.0[1].0)),
            Lane4(sin_quad_exact(v.0[2].0)),
            Lane4(sin_quad_exact(v.0[3].0)),
        ]);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.sin()
    }
}

/// Exact-sine fallback for one all-active hash step, recomputing from the unchanged registers
/// so the hot path keeps no vector live across a call.
#[cold]
#[inline(never)]
pub(super) fn exec_sin_mul_fract_exact_slow(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    let v = regs[b].mul_add(regs[c], regs[d]);
    let s = v.sin();
    let m = s.mul(regs[k]);
    regs[a] = m;
    regs[e] = m.fract();
}

/// One all-active `MulAddUnaryMulFract` hash step: the sine runs over the whole 16-lane register
/// so the fast path checks range and materializes constants once instead of per quad.
#[inline(never)]
pub(super) fn exec_sin_mul_fract_active(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    let v = regs[b].mul_add(regs[c], regs[d]);
    if !sin_lane16_fast_range(v) {
        call_exact_sin_fallback(regs, op, op);
        return;
    }
    let zero = op_signed_zero(op);
    let s = sin_lane16_poly(v, zero);
    let m = s.mul(regs[k]);
    regs[a] = m;
    regs[e] = fract_lane16_with_cap(m, zero);
}

/// Exact-sine fallback for `exec_scalar_sin_chain_fast`, recomputing the scalar op and
/// multiply-add from the unchanged registers so the hot path keeps no vector live across a call.
#[cold]
#[inline(never)]
pub(super) fn exec_scalar_sin_chain_exact_slow(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
) {
    let kind = op1.e();
    let b = regs[usize::from(op1.b())];
    let c = regs[usize::from(op1.c())];
    let out = match kind {
        1 => b.mul(c),
        2 => b.add(c),
        _ => {
            let t = b.add(c);
            t.mul(regs[usize::from(op1.imm() as u8)])
        }
    };
    let write_reg = if kind == 3 { op1.d() } else { op1.a() };
    regs[usize::from(write_reg)] = out;
    let (a2, e2) = (op2.a(), op2.e());
    let (ob, oc, od, k) = (op2.b(), op2.c(), op2.d(), op2.imm() as u8);
    let v = regs[usize::from(ob)].mul_add(regs[usize::from(oc)], regs[usize::from(od)]);
    let s = v.sin();
    let m = s.mul(regs[usize::from(k)]);
    let fr = m.fract();
    regs[usize::from(a2)] = m;
    regs[usize::from(e2)] = fr;
}

/// Dispatches cold exact-sine fallbacks through a shared runtime-indexed table so TurboFan
/// keeps both cold exact evaluators out of line instead of inflating the fast polynomial frames.
type ExactSinFallbackFn = fn(&mut [Lane16; FAST_REG_CAP], FastOp, FastOp);

#[cold]
#[inline(never)]
fn exec_sin_mul_fract_exact_slow_pair(
    regs: &mut [Lane16; FAST_REG_CAP],
    op: FastOp,
    _unused: FastOp,
) {
    exec_sin_mul_fract_exact_slow(regs, op);
}

static EXACT_SIN_FALLBACK: [ExactSinFallbackFn; 2] = [
    exec_scalar_sin_chain_exact_slow,
    exec_sin_mul_fract_exact_slow_pair,
];

#[inline(always)]
fn call_exact_sin_fallback(regs: &mut [Lane16; FAST_REG_CAP], op1: FastOp, op2: FastOp) {
    let idx = usize::from(op1.tag() == super::Tag::MulAddUnaryMulFract);
    EXACT_SIN_FALLBACK[idx](regs, op1, op2);
}

/// Fast all-active form of a fused scalar op and safe-range sine step: the scalar result feeds
/// the sine's multiply-add directly and only the final register writes are stored.
#[inline(never)]
pub(super) fn exec_scalar_sin_chain_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
) {
    let kind = op1.e();
    let b = regs[usize::from(op1.b())];
    let c = regs[usize::from(op1.c())];
    let out = match kind {
        1 => b.mul(c),
        2 => b.add(c),
        _ => {
            let t = b.add(c);
            t.mul(regs[usize::from(op1.imm() as u8)])
        }
    };
    let write_reg = if kind == 3 { op1.d() } else { op1.a() };
    regs[usize::from(write_reg)] = out;
    let (a2, e2) = (op2.a(), op2.e());
    let (ob, oc, od, k) = (op2.b(), op2.c(), op2.d(), op2.imm() as u8);
    let vb = if ob == write_reg {
        out
    } else {
        regs[usize::from(ob)]
    };
    let vc = if oc == write_reg {
        out
    } else {
        regs[usize::from(oc)]
    };
    let vd = if od == write_reg {
        out
    } else {
        regs[usize::from(od)]
    };
    let v = vb.mul_add(vc, vd);
    if !sin_lane16_fast_range(v) {
        call_exact_sin_fallback(regs, op1, op2);
        return;
    }
    let zero = op_signed_zero(op1);
    let s = sin_lane16_poly(v, zero);
    let m = s.mul(regs[usize::from(k)]);
    let fr = fract_lane16_with_cap(m, zero);
    regs[usize::from(a2)] = m;
    regs[usize::from(e2)] = fr;
}

/// Partial-active fallback for a fused scalar op and sine step: runs the scalar op exactly as the
/// unfused stream and then the existing masked sine step.
#[inline(never)]
pub(super) fn exec_scalar_sin_chain_masked(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op1: FastOp,
    op2: FastOp,
) {
    let kind = op1.e();
    match kind {
        1 => {
            let b = regs[usize::from(op1.b())];
            let c = if op1.c() == op1.b() {
                b
            } else {
                regs[usize::from(op1.c())]
            };
            regs[usize::from(op1.a())] = b.mul(c);
        }
        2 => {
            let v = regs[usize::from(op1.b())].add(regs[usize::from(op1.c())]);
            regs[usize::from(op1.a())] = v;
        }
        _ => {
            let b = regs[usize::from(op1.b())];
            let c = if op1.c() == op1.b() {
                b
            } else {
                regs[usize::from(op1.c())]
            };
            let t = b.add(c);
            let a = op1.a();
            let bimm = op1.imm() as u8;
            let r = if bimm == a {
                t
            } else {
                regs[usize::from(bimm)]
            };
            regs[usize::from(a)] = t;
            regs[usize::from(op1.d())] = t.mul(r);
        }
    }
    exec_sin_mul_fract_masked_fast(regs, active, op2);
}

/// Partial-active form of `exec_sin_mul_fract_active`: dead quads keep the previous register
/// value, so each quad tests its own active mask before the sine.
#[inline(never)]
pub(super) fn exec_sin_mul_fract_masked_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        let s = if active.0[q].mask_any() {
            v.sin()
        } else {
            regs[e].0[q]
        };
        let m = s.mul(regs[k].0[q]);
        regs[a].0[q] = m;
        regs[e].0[q] = m.fract();
    }
}

/// Aliased form of `exec_sin_mul_fract_fast`: the intermediate muladd and sine results land in
/// registers, so a later operand that aliases them reads the sequential value.
#[inline(never)]
pub(super) fn exec_sin_mul_fract_alias_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    if active.mask_all() {
        for q in 0..4 {
            let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
            regs[a].0[q] = v;
            let s = v.sin();
            regs[e].0[q] = s;
            let m = s.mul(regs[k].0[q]);
            regs[a].0[q] = m;
            regs[e].0[q] = m.fract();
        }
        return;
    }
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        regs[a].0[q] = v;
        let s = if active.0[q].mask_any() {
            let s = v.sin();
            regs[e].0[q] = s;
            s
        } else {
            regs[e].0[q]
        };
        let m = s.mul(regs[k].0[q]);
        regs[a].0[q] = m;
        regs[e].0[q] = m.fract();
    }
}

/// Masked-quad form of `exec_mul_add_unary_sin_fast`: outlined so the all-active sine path keeps
/// its constants and register live range without the per-quad mask checks.
#[inline(never)]
fn exec_mul_add_unary_sin_masked(regs: &mut [Lane16; FAST_REG_CAP], active: &Lane16, op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        regs[a].0[q] = v;
        if active.0[q].mask_any() {
            regs[e].0[q] = v.sin();
        }
    }
}

/// Exact-sine fallback for `exec_mul_add_unary_sin_fast`'s all-active path.
#[cold]
#[inline(never)]
pub(super) fn exec_mul_add_unary_sin_exact_slow(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let v = regs[b].mul_add(regs[c], regs[d]);
    let s = v.sin();
    regs[a] = v;
    regs[e] = s;
}

/// `MulAdd` followed by `Sin` of its result: one pass over live quads keeps the multiply-add
/// value in a register instead of storing and reloading the destination.
#[inline(never)]
pub(super) fn exec_mul_add_unary_sin_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    if !all_active {
        exec_mul_add_unary_sin_masked(regs, active, op);
        return;
    }
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let v = regs[b].mul_add(regs[c], regs[d]);
    if !sin_lane16_fast_range(v) {
        exec_mul_add_unary_sin_exact_slow(regs, op);
        return;
    }
    let s = sin_lane16_poly(v, op_signed_zero(op));
    regs[a] = v;
    regs[e] = s;
}

/// Two chained `ArgDot3VecFmsub` steps with the same base, scalar and mask: each quad runs
/// `dot -> fmsub -> dot -> fmsub` in registers and skips the overwritten intermediate dot.
#[inline(never)]
pub(super) fn exec_arg_dot3_vec_fmsub2_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dot1, dot2, dir1, base) = (op.a(), op.b(), op.c(), op.d());
    let fdst1 = op.e();
    let fdst2 = op.imm() as u8;
    let s_reg = (op.imm() >> 8) as u8;
    let (d0, d1, d2) = (
        usize::from(dir1),
        usize::from(dir1.wrapping_add(1)),
        usize::from(dir1.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let (o10, o11, o12) = (
        usize::from(dot1),
        usize::from(dot1.wrapping_add(1)),
        usize::from(dot1.wrapping_add(2)),
    );
    let (o20, o21, o22) = (
        usize::from(dot2),
        usize::from(dot2.wrapping_add(1)),
        usize::from(dot2.wrapping_add(2)),
    );
    let (e0, e1, e2) = (
        usize::from(fdst1),
        usize::from(fdst1.wrapping_add(1)),
        usize::from(fdst1.wrapping_add(2)),
    );
    let (f0, f1, f2) = (
        usize::from(fdst2),
        usize::from(fdst2.wrapping_add(1)),
        usize::from(fdst2.wrapping_add(2)),
    );
    let sk = usize::from(s_reg);
    for q in 0..4 {
        if all_active || active.0[q].mask_any() {
            let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
            let (bx1, by1, bz1) =
                arg_dot3_quad4_dir::<true>(regs, dx, dy, dz, b0, b1, b2, o10, base, q);
            regs[o10].0[q] = bx1;
            regs[o11].0[q] = by1;
            regs[o12].0[q] = bz1;
            let sv1 = regs[sk].0[q];
            let p1x = dx.mul_sub(sv1, bx1);
            let p1y = dy.mul_sub(sv1, by1);
            let p1z = dz.mul_sub(sv1, bz1);
            regs[e0].0[q] = p1x;
            regs[e1].0[q] = p1y;
            regs[e2].0[q] = p1z;
            let (bx2, by2, bz2) =
                arg_dot3_quad4_dir::<true>(regs, p1x, p1y, p1z, b0, b1, b2, o20, base, q);
            regs[o20].0[q] = bx2;
            regs[o21].0[q] = by2;
            regs[o22].0[q] = bz2;
            let sv2 = regs[sk].0[q];
            let p2x = p1x.mul_sub(sv2, bx2);
            let p2y = p1y.mul_sub(sv2, by2);
            let p2z = p1z.mul_sub(sv2, bz2);
            regs[f0].0[q] = p2x;
            regs[f1].0[q] = p2y;
            regs[f2].0[q] = p2z;
        } else {
            let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
            let sv1 = regs[sk].0[q];
            let p1x = dx.mul_sub(sv1, regs[o10].0[q]);
            let p1y = dy.mul_sub(sv1, regs[o11].0[q]);
            let p1z = dz.mul_sub(sv1, regs[o12].0[q]);
            regs[e0].0[q] = p1x;
            regs[e1].0[q] = p1y;
            regs[e2].0[q] = p1z;
            let sv2 = regs[sk].0[q];
            let p2x = p1x.mul_sub(sv2, regs[o20].0[q]);
            let p2y = p1y.mul_sub(sv2, regs[o21].0[q]);
            let p2z = p1z.mul_sub(sv2, regs[o22].0[q]);
            regs[f0].0[q] = p2x;
            regs[f1].0[q] = p2y;
            regs[f2].0[q] = p2z;
        }
    }
}

/// The four-candidate `ArgDot3` scan plus the general form, outlined so `run` holds neither
/// unrolled scan and carries no three-lane live set across the dispatch table.
#[inline(never)]
pub(super) fn exec_arg_dot3_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dst, dir, base) = (op.a(), op.b(), op.c());
    let disjoint = op.e() & 0x80 != 0;
    let cmp_byte = op.e() & 0x7F;
    if op.imm() == SELF_SEED_SCORE && cmp_byte == CmpOp::Gt as u8 && op.d() == 4 && disjoint {
        exec_arg_dot3_quads_fast(regs, active, all_active, dst, dir, base);
    } else {
        exec_arg_dot3_general(
            &mut regs[..],
            active,
            u16::from(dst),
            u16::from(dir),
            u16::from(base),
            op.imm(),
            op.d(),
            super::cmp_from(cmp_byte),
        );
    }
}

/// The four-candidate `ReduceDot3` scan plus the general form, split from `ArgDot3` so the tag
/// dispatch needs no branch inside the scan.
#[inline(never)]
pub(super) fn exec_reduce_dot3_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dst, dir, base) = (op.a(), op.b(), op.c());
    let disjoint = op.e() & 0x80 != 0;
    let is_min = op.e() & 1 != 0;
    if op.d() == 4 && disjoint {
        if is_min {
            reduce_dot3_quads::<true>(regs, active, all_active, dst, dir, base);
        } else {
            reduce_dot3_quads::<false>(regs, active, all_active, dst, dir, base);
        }
    } else {
        exec_reduce_dot3(
            &mut regs[..],
            active,
            u16::from(dst),
            u16::from(dir),
            u16::from(base),
            op.d(),
            is_min,
        );
    }
}
