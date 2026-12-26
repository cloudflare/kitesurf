// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-wide SIMD math (`Lane16` = 4 x `Lane4`, each `Lane4` = one 2x2 pixel quad).
//! On `wasm32` with `+simd128` this lowers directly to `v128` instructions. On host targets it
//! uses aligned `[u32; 4]` arrays that LLVM auto-vectorizes and that share bit-exact mask layout.

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4, f32x4_abs, f32x4_add, f32x4_ceil, f32x4_convert_i32x4, f32x4_convert_u32x4, f32x4_div,
    f32x4_eq, f32x4_extract_lane, f32x4_floor, f32x4_ge, f32x4_gt, f32x4_le, f32x4_lt, f32x4_mul,
    f32x4_ne, f32x4_nearest, f32x4_neg, f32x4_pmax, f32x4_pmin, f32x4_splat, f32x4_sqrt, f32x4_sub,
    f32x4_trunc, i32x4, i32x4_abs, i32x4_add, i32x4_all_true, i32x4_bitmask, i32x4_eq,
    i32x4_extract_lane, i32x4_ge, i32x4_gt, i32x4_le, i32x4_lt, i32x4_max, i32x4_min, i32x4_mul,
    i32x4_ne, i32x4_neg, i32x4_shl, i32x4_shr, i32x4_shuffle, i32x4_splat, i32x4_sub,
    i32x4_trunc_sat_f32x4, i8x16_bitmask, i8x16_shuffle, u16x8_extend_low_u8x16,
    u32x4_extend_low_u16x8, u32x4_ge, u32x4_gt, u32x4_le, u32x4_lt, u32x4_max, u32x4_min,
    u32x4_trunc_sat_f32x4, v128, v128_and, v128_andnot, v128_any_true, v128_not, v128_or, v128_xor,
};

#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
use core::arch::wasm32::{i16x8_narrow_i32x4, u8x16_narrow_i16x8, v128_bitselect};

#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
use core::arch::wasm32::{
    f32x4_relaxed_madd, f32x4_relaxed_max, f32x4_relaxed_min, f32x4_relaxed_nmadd,
    i32x4_relaxed_laneselect, i32x4_relaxed_trunc_f32x4,
};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const LN_2: f32 = core::f32::consts::LN_2;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const INV_LN_2: f32 = core::f32::consts::LOG2_E;
const FRAC_PI_2: f32 = core::f32::consts::FRAC_PI_2;
const PI: f32 = core::f32::consts::PI;

/// Angles inside `+-TRIG_FAST_LIMIT` take the SIMD polynomial; larger ones (and NaN/inf) take the
/// exact scalar `sin`/`cos` per lane, where three-term Cody-Waite reduction loses precision.
const TRIG_FAST_LIMIT: f32 = 65_536.0;

/// `log2(1 + f) / f` degree-8 minimax on `[sqrt(0.5) - 1, sqrt(2) - 1]`, `INV_LN_2` folded in.
/// Degree 8 keeps `log2` and `log` within OpenGL ES 3.0's 3-ULP highp precision bound.
pub(crate) const LOG2_C: [f32; 9] = [
    core::f32::consts::LOG2_E,
    -0.721_347_45,
    0.480_903_06,
    -0.360_696_97,
    0.288_151,
    -0.239_127_4,
    0.213_612_06,
    -0.205_696_46,
    0.129_903_11,
];

/// `a * b + c` in one instruction where the target has FMA: `f32x4.relaxed_madd`, which is
/// `vfmadd231ps` on x86_64. Without `+relaxed-simd` the multiply and add stay separate, so the
/// polynomial rounds twice exactly as before.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn madd(a: v128, b: v128, c: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        f32x4_relaxed_madd(a, b, c)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        f32x4_add(f32x4_mul(a, b), c)
    }
}

/// `c - a * b` in one instruction under `+relaxed-simd` (`f32x4.relaxed_nmadd`): the Cody-Waite
/// reduction step `r - k * PI`, and `1 - r2 * 0.5` in `cos`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn nmadd(a: v128, b: v128, c: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        f32x4_relaxed_nmadd(a, b, c)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        f32x4_sub(c, f32x4_mul(a, b))
    }
}

/// Lane-wise `mask ? a : b`. `i32x4.relaxed_laneselect` equals `v128.bitselect` only when every
/// 32-bit mask lane is all-0s or all-1s, which holds for every caller here and in the shader VM:
/// each mask is a comparison, `mask_from_bools`, `sign_mask` or an `and`/`or`/`not` of those.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn laneselect(a: v128, b: v128, mask: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        i32x4_relaxed_laneselect(a, b, mask)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        v128_bitselect(a, b, mask)
    }
}

/// `i32x4.trunc_sat` for input already finite and inside `[-2^31, 2^31 - 1]`, where relaxed trunc
/// is exact and skips the saturation. Do not widen this: `relaxed_trunc` is implementation-defined
/// on overflow and NaN, so `to_u8x4` (which needs saturation for `inf` and `1e30`) keeps
/// `i32x4_trunc_sat_f32x4`; the sin/cos fast paths only pass `k` bounded by `TRIG_FAST_LIMIT`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub fn trunc_i32_bounded_v128(x: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        i32x4_relaxed_trunc_f32x4(x)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        i32x4_trunc_sat_f32x4(x)
    }
}

/// 4-wide float/mask lane representing one 2x2 quad: `[TL, TR, BL, BR]`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Lane4(pub v128);

/// 4-wide float/mask lane representing one 2x2 quad: `[TL, TR, BL, BR]`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[derive(Clone, Copy)]
#[repr(C, align(16))]
pub struct Lane4(pub [u32; 4]);

impl core::fmt::Debug for Lane4 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Lane4").field(&self.to_f32s()).finish()
    }
}

/// 16-wide register: 4 independent 2x2 quads (64 bytes, one cache line).
#[derive(Clone, Copy, Debug)]
#[repr(C, align(64))]
pub struct Lane16(pub [Lane4; 4]);

/// `min(x, bound)` for a finite bound, keeping a NaN in `x`. LLVM lowers `pmin` to
/// `relaxed_min`, whose x86 second-operand NaN rule keeps the bound; putting the bound first
/// under `+relaxed-simd` keeps `x` on x86 and NaN on ARM64.
#[inline(always)]
fn bound_min(bound: Lane4, x: Lane4) -> Lane4 {
    #[cfg(all(
        target_arch = "wasm32",
        target_feature = "simd128",
        target_feature = "relaxed-simd"
    ))]
    {
        Lane4(f32x4_relaxed_min(bound.0, x.0))
    }
    #[cfg(all(
        target_arch = "wasm32",
        target_feature = "simd128",
        not(target_feature = "relaxed-simd")
    ))]
    {
        Lane4(f32x4_pmin(x.0, bound.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        x.min(bound)
    }
}

/// `max(x, bound)` for a finite bound, keeping a NaN in `x`; see `bound_min`.
#[inline(always)]
fn bound_max(bound: Lane4, x: Lane4) -> Lane4 {
    #[cfg(all(
        target_arch = "wasm32",
        target_feature = "simd128",
        target_feature = "relaxed-simd"
    ))]
    {
        Lane4(f32x4_relaxed_max(bound.0, x.0))
    }
    #[cfg(all(
        target_arch = "wasm32",
        target_feature = "simd128",
        not(target_feature = "relaxed-simd")
    ))]
    {
        Lane4(f32x4_pmax(x.0, bound.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        x.max(bound)
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_cos_fast_v128(x: v128) -> (v128, v128) {
    const TWO_OVER_PI: f32 = core::f32::consts::FRAC_2_PI;
    // 8-bit `PIO2_1` and 6-bit `PIO2_2` make `k * PIO2_{1,2}` exact for all `|k| < 65536`.
    const PIO2_1: f32 = 1.570_312_5;
    const PIO2_2: f32 = 0.000_480_651_86;
    const PIO2_3: f32 = 3.174_939_4e-6;
    let k = f32x4_nearest(f32x4_mul(x, f32x4_splat(TWO_OVER_PI)));
    // Explicit multiply-then-subtract: `+relaxed-simd` fuses `nmadd`, which rounds once and
    // drifts from the `+simd128` arm as `k` grows.
    let mut r = f32x4_sub(x, f32x4_mul(k, f32x4_splat(PIO2_1)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PIO2_2)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PIO2_3)));
    let r2 = f32x4_mul(r, r);

    let mut s = f32x4_splat(-1.951_529_6e-4);
    s = madd(s, r2, f32x4_splat(8.332_161e-3));
    s = madd(s, r2, f32x4_splat(-1.666_665_5e-1));
    let sin = madd(f32x4_mul(r, r2), s, r);

    let mut c = f32x4_splat(2.443_315_7e-5);
    c = madd(c, r2, f32x4_splat(-1.388_731_6e-3));
    c = madd(c, r2, f32x4_splat(4.166_664_6e-2));
    let cos = madd(
        f32x4_mul(r2, r2),
        c,
        nmadd(r2, f32x4_splat(0.5), f32x4_splat(1.0)),
    );

    let q = trunc_i32_bounded_v128(k);
    let (s, c) = quadrant_pair_v128(q, sin, cos);
    (s, c)
}

/// `sin`/`cos` of every lane through the exact scalar functions, for huge angles, NaN and inf.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_cos_exact_v128(x: v128) -> (v128, v128) {
    (sin_exact_v128(x), cos_exact_v128(x))
}

/// Every lane inside `+-TRIG_FAST_LIMIT`. `f32x4_le` yields a canonical all-0/all-1 lane mask, so
/// `mask_all` (`vpmovmskb` + `cmp`) replaces `i32x4_all_true`'s `vpxor`/`vpcmpeqd`/`vptest`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn trig_fast_v128(x: v128) -> bool {
    Lane4(f32x4_le(f32x4_abs(x), f32x4_splat(TRIG_FAST_LIMIT))).mask_all()
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_cos_v128(x: v128) -> (v128, v128) {
    if trig_fast_v128(x) {
        sin_cos_fast_v128(x)
    } else {
        sin_cos_exact_v128(x)
    }
}

/// Single-output `sin` on `|x| <= TRIG_FAST_LIMIT`: Cody-Waite reduction by `k * pi` into
/// `[-pi/2, pi/2]` and a degree-7 odd minimax in Estrin form. The sign is bit 0 of `k` shifted
/// into bit 31. The reduction multiplies then subtracts, so both SIMD feature sets agree.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_fast_v128(x: v128) -> v128 {
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    // `+ 0.0` turns `k = -0.0` into `+0.0`, so `sin(-0.0)` keeps its sign.
    let k = f32x4_add(
        f32x4_nearest(f32x4_mul(x, f32x4_splat(core::f32::consts::FRAC_1_PI))),
        f32x4_splat(0.0),
    );
    let mut r = f32x4_sub(x, f32x4_mul(k, f32x4_splat(PI_1)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_2)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_3)));
    let r2 = f32x4_mul(r, r);
    let r4 = f32x4_mul(r2, r2);
    let p = madd(
        r4,
        madd(f32x4_splat(C7), r2, f32x4_splat(C5)),
        madd(f32x4_splat(C3), r2, f32x4_splat(C1)),
    );
    let y = f32x4_mul(r, p);
    v128_xor(y, i32x4_shl(trunc_i32_bounded_v128(k), 31))
}

/// `sin` of every lane through the exact scalar function, for huge angles, NaN and inf.
/// `extern "C"` passes `v128` by value in wasm, so callers need no shadow-stack ABI slot.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(improper_ctypes_definitions)]
#[cold]
#[inline(never)]
extern "C" fn sin_exact_v128(x: v128) -> v128 {
    f32x4(
        f32x4_extract_lane::<0>(x).sin(),
        f32x4_extract_lane::<1>(x).sin(),
        f32x4_extract_lane::<2>(x).sin(),
        f32x4_extract_lane::<3>(x).sin(),
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_v128(x: v128) -> v128 {
    if trig_fast_v128(x) {
        sin_fast_v128(x)
    } else {
        sin_exact_v128(x)
    }
}

/// Single-output `cos` on `|x| <= TRIG_FAST_LIMIT`: the same reduction as `sin_fast_v128` and a
/// degree-8 even minimax with `c0 = 1` (so `cos(0) == 1`), Estrin form. The sign is `(-1)^k`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cos_fast_v128(x: v128) -> v128 {
    const C2: f32 = -0.499_999_9;
    const C4: f32 = 0.041_665_67;
    const C6: f32 = -0.001_386_861_1;
    const C8: f32 = 0.000_023_476_086;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    let k = f32x4_nearest(f32x4_mul(x, f32x4_splat(core::f32::consts::FRAC_1_PI)));
    let mut r = f32x4_sub(x, f32x4_mul(k, f32x4_splat(PI_1)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_2)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_3)));
    let s = f32x4_mul(r, r);
    let s2 = f32x4_mul(s, s);
    let p01 = madd(f32x4_splat(C2), s, f32x4_splat(1.0));
    let p23 = madd(f32x4_splat(C6), s, f32x4_splat(C4));
    let p = madd(s2, madd(f32x4_splat(C8), s2, p23), p01);
    v128_xor(p, i32x4_shl(trunc_i32_bounded_v128(k), 31))
}

/// `cos` of every lane through the exact scalar function, for huge angles, NaN and inf.
/// `extern "C"` passes `v128` by value in wasm, so callers need no shadow-stack ABI slot.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(improper_ctypes_definitions)]
#[cold]
#[inline(never)]
extern "C" fn cos_exact_v128(x: v128) -> v128 {
    f32x4(
        f32x4_extract_lane::<0>(x).cos(),
        f32x4_extract_lane::<1>(x).cos(),
        f32x4_extract_lane::<2>(x).cos(),
        f32x4_extract_lane::<3>(x).cos(),
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cos_v128(x: v128) -> v128 {
    if trig_fast_v128(x) {
        cos_fast_v128(x)
    } else {
        cos_exact_v128(x)
    }
}

/// Applies the `k * pi/2` quadrant to a reduced `(sin r, cos r)` pair: `(sin x, cos x)`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn quadrant_pair_v128(q: v128, sin: v128, cos: v128) -> (v128, v128) {
    // Odd `k` swaps the pair; bit 1 of `k` sets the sign, and `cos` is `sin` at `k + 1`,
    // whose sign mask is this one flipped by bit 0 of `k`. Reuse bit 0's sign bit for the
    // odd mask.
    let bit0 = i32x4_shl(q, 31);
    let odd = i32x4_shr(bit0, 31);
    let neg_sin = i32x4_shl(v128_and(q, i32x4_splat(2)), 30);
    let neg_cos = v128_xor(neg_sin, bit0);
    let s = v128_xor(laneselect(cos, sin, odd), neg_sin);
    let c = v128_xor(laneselect(sin, cos, odd), neg_cos);
    (s, c)
}

/// `log2` core for positive finite input: subtract the `sqrt(0.5)` bit pattern to split the
/// exponent and put the mantissa in `[sqrt(0.5), sqrt(2))` without a compare or select, then
/// evaluate the division-free degree-8 minimax in `f = m - 1` (Estrin, `INV_LN_2` folded into
/// `LOG2_C`). Non-finite input returns `x` for `pow`; other non-positive input is clamped.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn log2_pos_fast_v128(x: v128) -> v128 {
    const BIAS_BITS: i32 = 0x3f35_04f3;
    let c = i32x4_max(x, i32x4_splat(f32::MIN_POSITIVE.to_bits() as i32));
    let u = i32x4_sub(c, i32x4_splat(BIAS_BITS));
    let e = f32x4_convert_i32x4(i32x4_shr(u, 23));
    let m = i32x4_add(
        v128_and(u, i32x4_splat(0x007f_ffff)),
        i32x4_splat(BIAS_BITS),
    );
    let f = f32x4_sub(m, f32x4_splat(1.0));
    let f2 = f32x4_mul(f, f);
    let f4 = f32x4_mul(f2, f2);
    let p01 = madd(f32x4_splat(LOG2_C[1]), f, f32x4_splat(LOG2_C[0]));
    let p23 = madd(f32x4_splat(LOG2_C[3]), f, f32x4_splat(LOG2_C[2]));
    let p45 = madd(f32x4_splat(LOG2_C[5]), f, f32x4_splat(LOG2_C[4]));
    let p67 = madd(f32x4_splat(LOG2_C[7]), f, f32x4_splat(LOG2_C[6]));
    let p47 = madd(f2, p67, p45);
    let p03 = madd(f2, p23, p01);
    let p = madd(f4, madd(f4, f32x4_splat(LOG2_C[8]), p47), p03);
    let y = madd(f, p, e);
    let nonfinite = f32x4_ne(f32x4_sub(x, x), f32x4_splat(0.0));
    laneselect(x, y, nonfinite)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::should_implement_trait)]
impl Lane4 {
    #[inline(always)]
    pub fn splat_f32(v: f32) -> Self {
        Self(f32x4_splat(v))
    }

    #[inline(always)]
    pub fn from_f32s(a: f32, b: f32, c: f32, d: f32) -> Self {
        Self(f32x4(a, b, c, d))
    }

    #[inline(always)]
    pub fn from_bits(bits: [u32; 4]) -> Self {
        Self(f32x4(
            f32::from_bits(bits[0]),
            f32::from_bits(bits[1]),
            f32::from_bits(bits[2]),
            f32::from_bits(bits[3]),
        ))
    }

    #[inline(always)]
    pub fn zero() -> Self {
        Self(f32x4_splat(0.0))
    }

    #[inline(always)]
    pub fn all_ones() -> Self {
        Self(i32x4_splat(-1))
    }

    #[inline(always)]
    pub fn mask_from_bools(m: [bool; 4]) -> Self {
        Self::from_bits(m.map(|b| if b { u32::MAX } else { 0 }))
    }

    #[inline(always)]
    pub fn to_f32s(self) -> [f32; 4] {
        [
            f32x4_extract_lane::<0>(self.0),
            f32x4_extract_lane::<1>(self.0),
            f32x4_extract_lane::<2>(self.0),
            f32x4_extract_lane::<3>(self.0),
        ]
    }

    #[inline(always)]
    pub fn to_bits(self) -> [u32; 4] {
        let f = self.to_f32s();
        [
            f[0].to_bits(),
            f[1].to_bits(),
            f[2].to_bits(),
            f[3].to_bits(),
        ]
    }

    #[inline(always)]
    pub fn add(self, r: Self) -> Self {
        Self(f32x4_add(self.0, r.0))
    }
    #[inline(always)]
    pub fn sub(self, r: Self) -> Self {
        Self(f32x4_sub(self.0, r.0))
    }
    #[inline(always)]
    pub fn mul(self, r: Self) -> Self {
        Self(f32x4_mul(self.0, r.0))
    }
    #[inline(always)]
    pub fn div(self, r: Self) -> Self {
        Self(f32x4_div(self.0, r.0))
    }
    #[inline(always)]
    pub fn neg(self) -> Self {
        Self(f32x4_neg(self.0))
    }
    #[inline(always)]
    pub fn sqrt(self) -> Self {
        Self(f32x4_sqrt(self.0))
    }
    #[inline(always)]
    pub fn abs(self) -> Self {
        Self(f32x4_abs(self.0))
    }
    #[inline(always)]
    pub fn floor(self) -> Self {
        Self(f32x4_floor(self.0))
    }
    #[inline(always)]
    pub fn ceil(self) -> Self {
        Self(f32x4_ceil(self.0))
    }
    #[inline(always)]
    pub fn trunc(self) -> Self {
        Self(f32x4_trunc(self.0))
    }
    #[inline(always)]
    pub fn round(self) -> Self {
        Self(f32x4_nearest(self.0))
    }
    /// GLSL `min(x, y)` is `y < x ? y : x`, exactly `f32x4.pmin`. `relaxed_min` is cheaper on some
    /// JITs but picks either operand for a NaN, so it cannot replace this documented NaN order.
    #[inline(always)]
    pub fn min(self, r: Self) -> Self {
        Self(f32x4_pmin(self.0, r.0))
    }
    /// GLSL `max(x, y)` is `x < y ? y : x`, exactly `f32x4.pmax`; `min` explains why not relaxed.
    #[inline(always)]
    pub fn max(self, r: Self) -> Self {
        Self(f32x4_pmax(self.0, r.0))
    }
    #[inline(always)]
    pub fn lt(self, r: Self) -> Self {
        Self(f32x4_lt(self.0, r.0))
    }
    #[inline(always)]
    pub fn le(self, r: Self) -> Self {
        Self(f32x4_le(self.0, r.0))
    }
    #[inline(always)]
    pub fn gt(self, r: Self) -> Self {
        Self(f32x4_gt(self.0, r.0))
    }
    #[inline(always)]
    pub fn ge(self, r: Self) -> Self {
        Self(f32x4_ge(self.0, r.0))
    }
    #[inline(always)]
    pub fn eq(self, r: Self) -> Self {
        Self(f32x4_eq(self.0, r.0))
    }
    #[inline(always)]
    pub fn ne(self, r: Self) -> Self {
        Self(f32x4_ne(self.0, r.0))
    }
    #[inline(always)]
    pub fn and(self, r: Self) -> Self {
        Self(v128_and(self.0, r.0))
    }
    #[inline(always)]
    pub fn andnot(self, r: Self) -> Self {
        Self(v128_andnot(self.0, r.0))
    }
    #[inline(always)]
    pub fn or(self, r: Self) -> Self {
        Self(v128_or(self.0, r.0))
    }
    #[inline(always)]
    pub fn xor(self, r: Self) -> Self {
        Self(v128_xor(self.0, r.0))
    }
    #[inline(always)]
    pub fn not(self) -> Self {
        Self(v128_not(self.0))
    }
    /// `mask ? t : f`; every caller passes a lane mask, which is what `laneselect` requires.
    #[inline(always)]
    pub fn select(mask: Self, t: Self, f: Self) -> Self {
        Self(laneselect(t.0, f.0, mask.0))
    }
    /// `mask ? self : 0` for a canonical lane mask: one `v128.and` on x86-64 and ARM64, where
    /// `select(mask, self, zero)` is three ops without `+relaxed-simd`.
    #[inline(always)]
    pub fn mask_zero(self, mask: Self) -> Self {
        Self(v128_and(self.0, mask.0))
    }
    /// `self * b + c` in one fused instruction on `+relaxed-simd` (`vfmadd231ps` on x86_64).
    #[inline(always)]
    pub fn mul_add(self, b: Self, c: Self) -> Self {
        Self(madd(self.0, b.0, c.0))
    }
    /// `c - self * b`, one fused instruction on `+relaxed-simd` (`vfnmadd231ps` on x86_64).
    #[inline(always)]
    pub fn neg_mul_add(self, b: Self, c: Self) -> Self {
        Self(nmadd(self.0, b.0, c.0))
    }
    /// `self * b - c`, one fused instruction on `+relaxed-simd`.
    #[inline(always)]
    pub fn mul_sub(self, b: Self, c: Self) -> Self {
        Self(madd(self.0, b.0, f32x4_neg(c.0)))
    }
    #[inline(always)]
    pub fn any_true(self) -> bool {
        v128_any_true(self.0)
    }
    #[inline(always)]
    pub fn all_true(self) -> bool {
        i32x4_all_true(self.0)
    }
    /// Any lane with bit 7 set: one `vpmovmskb` on x86-64 where `any_true` is three ops. Only
    /// valid for a canonical all-0/all-1 lane mask, unlike `any_true`.
    #[inline(always)]
    pub fn mask_any(self) -> bool {
        i8x16_bitmask(self.0) != 0
    }
    /// Every lane all-ones (`vpmovmskb == 0xffff`), for a canonical lane mask only.
    #[inline(always)]
    pub fn mask_all(self) -> bool {
        i8x16_bitmask(self.0) == 0xffff
    }
    /// Extracts the 4-bit sign mask (`bit i` = MSB of lane `i`; `0..=15` for comparison masks).
    #[inline(always)]
    pub fn bitmask(self) -> u32 {
        i32x4_bitmask(self.0) as u32
    }

    /// Unpacks four `u8` bytes into `0.0..=255.0` float lanes in four SIMD instructions.
    #[inline(always)]
    pub fn from_u8x4(px: [u8; 4]) -> Self {
        let word = u32::from_le_bytes(px) as i32;
        let v = i32x4(word, 0, 0, 0);
        let u16s = u16x8_extend_low_u8x16(v);
        let u32s = u32x4_extend_low_u16x8(u16s);
        Self(f32x4_convert_u32x4(u32s))
    }

    /// Scales four lanes to `0..=255` with round-to-nearest. Under `+relaxed-simd`, clamp to
    /// `[0, 255]` and zero NaN lanes (`eq(x, x)` mask) before the bounded trunc, so `inf` and
    /// `1e30` saturate at 0 and 255; `madd` matches `mul`+`add` on `[0, 1]`. Without
    /// `+relaxed-simd`, `i32x4.trunc_sat` saturates by itself.
    #[inline(always)]
    fn to_u8x4_i32(self) -> v128 {
        let scaled = madd(self.0, f32x4_splat(255.0), f32x4_splat(0.5));
        #[cfg(target_feature = "relaxed-simd")]
        {
            let clamped = f32x4_pmin(f32x4_splat(255.0), f32x4_pmax(f32x4_splat(0.0), scaled));
            let finite = v128_and(clamped, f32x4_eq(scaled, scaled));
            trunc_i32_bounded_v128(finite)
        }
        #[cfg(not(target_feature = "relaxed-simd"))]
        {
            i32x4_trunc_sat_f32x4(scaled)
        }
    }

    /// Packs four float lanes to `[u8; 4]` with round-to-nearest and the same saturation.
    /// Under `+relaxed-simd` the clamped lanes are already bytes, so one shuffle packs them.
    #[inline(always)]
    pub fn to_u8x4(self) -> [u8; 4] {
        let i32s = self.to_u8x4_i32();
        #[cfg(target_feature = "relaxed-simd")]
        {
            let u8s =
                i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i32s, i32s);
            (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
        }
        #[cfg(not(target_feature = "relaxed-simd"))]
        {
            let i16s = i16x8_narrow_i32x4(i32s, i32s);
            let u8s = u8x16_narrow_i16x8(i16s, i16s);
            (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
        }
    }

    /// Packs four SOA channel quads into interleaved RGBA8 pixels `[TL, TR, BL, BR]`, with the
    /// same saturation as `to_u8x4`. Under `+relaxed-simd` the clamped lanes are already
    /// `0..=255`, so three shifts and three ORs interleave them without narrows or shuffles.
    #[inline(always)]
    pub fn pack_rgba8_quad(r: Self, g: Self, b: Self, a: Self) -> [[u8; 4]; 4] {
        #[cfg(target_feature = "relaxed-simd")]
        {
            let ri = r.to_u8x4_i32();
            let gi = g.to_u8x4_i32();
            let bi = b.to_u8x4_i32();
            let ai = a.to_u8x4_i32();
            let rgba = v128_or(
                v128_or(ri, i32x4_shl(gi, 8)),
                v128_or(i32x4_shl(bi, 16), i32x4_shl(ai, 24)),
            );
            [
                (i32x4_extract_lane::<0>(rgba) as u32).to_le_bytes(),
                (i32x4_extract_lane::<1>(rgba) as u32).to_le_bytes(),
                (i32x4_extract_lane::<2>(rgba) as u32).to_le_bytes(),
                (i32x4_extract_lane::<3>(rgba) as u32).to_le_bytes(),
            ]
        }
        #[cfg(not(target_feature = "relaxed-simd"))]
        {
            let rg = i16x8_narrow_i32x4(r.to_u8x4_i32(), g.to_u8x4_i32());
            let ba = i16x8_narrow_i32x4(b.to_u8x4_i32(), a.to_u8x4_i32());
            let planar = u8x16_narrow_i16x8(rg, ba);
            let px = i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(
                planar, planar,
            );
            [
                (i32x4_extract_lane::<0>(px) as u32).to_le_bytes(),
                (i32x4_extract_lane::<1>(px) as u32).to_le_bytes(),
                (i32x4_extract_lane::<2>(px) as u32).to_le_bytes(),
                (i32x4_extract_lane::<3>(px) as u32).to_le_bytes(),
            ]
        }
    }

    /// Transposes four 4-lane vectors (4x4 AoS <-> SoA) in eight SIMD shuffle instructions.
    #[inline(always)]
    pub fn transpose4(r: [Self; 4]) -> [Self; 4] {
        let t0 = i32x4_shuffle::<0, 1, 4, 5>(r[0].0, r[1].0);
        let t1 = i32x4_shuffle::<2, 3, 6, 7>(r[0].0, r[1].0);
        let t2 = i32x4_shuffle::<0, 1, 4, 5>(r[2].0, r[3].0);
        let t3 = i32x4_shuffle::<2, 3, 6, 7>(r[2].0, r[3].0);
        [
            Self(i32x4_shuffle::<0, 2, 4, 6>(t0, t2)),
            Self(i32x4_shuffle::<1, 3, 5, 7>(t0, t2)),
            Self(i32x4_shuffle::<0, 2, 4, 6>(t1, t3)),
            Self(i32x4_shuffle::<1, 3, 5, 7>(t1, t3)),
        ]
    }

    /// Exact reciprocal square root (`1 / sqrt(x)`, two instructions): `+0` -> `+inf`, NaN -> NaN.
    #[inline(always)]
    pub fn rsqrt(self) -> Self {
        Self(f32x4_div(f32x4_splat(1.0), f32x4_sqrt(self.0)))
    }

    #[inline(always)]
    pub fn sin_cos(self) -> (Self, Self) {
        let (s, c) = sin_cos_v128(self.0);
        (Self(s), Self(c))
    }

    #[inline(always)]
    pub fn sin(self) -> Self {
        Self(sin_v128(self.0))
    }
    #[inline(always)]
    pub fn cos(self) -> Self {
        Self(cos_v128(self.0))
    }

    /// 2^x: round-to-nearest split and a degree-5 polynomial in Estrin form on [-0.5, 0.5].
    /// Clamping to `[-127, 128]` makes the exponent bits do the saturation: `128` becomes
    /// exponent `255` (`+inf` bits) and `-127` exponent `0` (`0.0` bits), so `p * exp_bits`
    /// alone saturates. `min`/`max` keep `NaN` so `exp2(NaN)` stays `NaN`.
    #[inline(always)]
    pub fn exp2(self) -> Self {
        let x = bound_max(
            Self::splat_f32(-127.0),
            bound_min(Self::splat_f32(128.0), self),
        )
        .0;
        let n = f32x4_nearest(x);
        let f = f32x4_sub(x, n);
        let f2 = f32x4_mul(f, f);
        let p01 = madd(f32x4_splat(6.931_471_8e-1), f, f32x4_splat(1.0));
        let p23 = madd(f32x4_splat(5.550_357e-2), f, f32x4_splat(2.402_234_8e-1));
        let p45 = madd(f32x4_splat(1.339_086_7e-3), f, f32x4_splat(9.666_374e-3));
        let p = madd(f2, madd(f2, p45, p23), p01);
        // `n` is integral and clamped above, so the bounded trunc is exact here.
        let exp_bits = i32x4_shl(i32x4_add(trunc_i32_bounded_v128(n), i32x4_splat(127)), 23);
        Self(f32x4_mul(p, exp_bits))
    }

    #[inline(always)]
    pub fn exp(self) -> Self {
        self.mul(Self::splat_f32(INV_LN_2)).exp2()
    }

    /// log2(x): the division-free positive-finite core plus the exact IEEE edge cases. `+inf`
    /// and NaN come back from the core; `+-0` maps to `-inf` and negatives to NaN.
    #[inline(always)]
    pub fn log2(self) -> Self {
        let fast = log2_pos_fast_v128(self.0);
        let nonpositive = f32x4_le(self.0, f32x4_splat(0.0));
        let zero_or_nan = laneselect(
            f32x4_splat(f32::NEG_INFINITY),
            f32x4_splat(f32::NAN),
            f32x4_eq(self.0, f32x4_splat(0.0)),
        );
        Self(laneselect(zero_or_nan, fast, nonpositive))
    }

    /// Positive-finite `log2` without the IEEE tail; `pow` applies its own edge cases.
    #[inline(always)]
    pub(crate) fn log2_pos_fast(self) -> Self {
        Self(log2_pos_fast_v128(self.0))
    }

    #[inline(always)]
    pub fn log(self) -> Self {
        self.log2().mul(Self::splat_f32(LN_2))
    }

    /// 2x2 quad horizontal derivative: `[TR - TL, TR - TL, BR - BL, BR - BL]`.
    #[inline(always)]
    pub fn dfdx(self) -> Self {
        let right = i32x4_shuffle::<1, 1, 3, 3>(self.0, self.0);
        let left = i32x4_shuffle::<0, 0, 2, 2>(self.0, self.0);
        Self(f32x4_sub(right, left))
    }

    /// 2x2 quad vertical derivative: `[TL - BL, TR - BR, TL - BL, TR - BR]`, so
    /// `dFdy(gl_FragCoord.y)` is `+1.0` as GLSL defines it (down the window is positive).
    #[inline(always)]
    pub fn dfdy(self) -> Self {
        let bot = i32x4_shuffle::<2, 3, 2, 3>(self.0, self.0);
        let top = i32x4_shuffle::<0, 1, 0, 1>(self.0, self.0);
        Self(f32x4_sub(top, bot))
    }

    /// `|x - right/left neighbour| + |x - up/down neighbour|` in two shuffles.
    #[inline(always)]
    pub fn fwidth(self) -> Self {
        let horiz = i32x4_shuffle::<1, 0, 3, 2>(self.0, self.0);
        let vert = i32x4_shuffle::<2, 3, 0, 1>(self.0, self.0);
        let dx = f32x4_sub(self.0, horiz);
        let dy = f32x4_sub(self.0, vert);
        Self(f32x4_add(f32x4_abs(dx), f32x4_abs(dy)))
    }

    /// Lane mask of the IEEE sign bit: true for `-0.0` and every value with bit 31 set.
    #[inline(always)]
    pub fn sign_mask(self) -> Self {
        Self(i32x4_lt(self.0, i32x4_splat(0)))
    }

    #[inline(always)]
    pub fn splat_bits(bits: u32) -> Self {
        Self(i32x4_splat(bits as i32))
    }

    #[inline(always)]
    pub fn splat_i32(v: i32) -> Self {
        Self::splat_bits(v as u32)
    }

    #[inline(always)]
    pub fn splat_u32(v: u32) -> Self {
        Self::splat_bits(v)
    }

    #[inline(always)]
    pub fn to_i32s(self) -> [i32; 4] {
        self.to_bits().map(|b| b as i32)
    }

    #[inline(always)]
    pub fn to_u32s(self) -> [u32; 4] {
        self.to_bits()
    }

    #[inline(always)]
    fn from_words(w: [u32; 4]) -> Self {
        Self(i32x4(w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32))
    }

    #[inline(always)]
    fn map_words2(self, r: Self, f: impl Fn(u32, u32) -> u32) -> Self {
        let (a, b) = (self.to_u32s(), r.to_u32s());
        Self::from_words([f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])])
    }

    #[inline(always)]
    fn map_words1(self, f: impl Fn(u32) -> u32) -> Self {
        let a = self.to_u32s();
        Self::from_words([f(a[0]), f(a[1]), f(a[2]), f(a[3])])
    }

    #[inline(always)]
    pub fn i32_add(self, r: Self) -> Self {
        Self(i32x4_add(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_sub(self, r: Self) -> Self {
        Self(i32x4_sub(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_mul(self, r: Self) -> Self {
        Self(i32x4_mul(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_div(self, r: Self) -> Self {
        self.map_words2(r, |a, b| i32_div_word(a as i32, b as i32) as u32)
    }

    #[inline(always)]
    pub fn u32_div(self, r: Self) -> Self {
        self.map_words2(r, u32_div_word)
    }

    #[inline(always)]
    pub fn i32_rem(self, r: Self) -> Self {
        self.map_words2(r, |a, b| i32_rem_word(a as i32, b as i32) as u32)
    }

    #[inline(always)]
    pub fn u32_rem(self, r: Self) -> Self {
        self.map_words2(r, u32_rem_word)
    }

    #[inline(always)]
    pub fn i32_min(self, r: Self) -> Self {
        Self(i32x4_min(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_max(self, r: Self) -> Self {
        Self(i32x4_max(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_min(self, r: Self) -> Self {
        Self(u32x4_min(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_max(self, r: Self) -> Self {
        Self(u32x4_max(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_eq(self, r: Self) -> Self {
        Self(i32x4_eq(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_ne(self, r: Self) -> Self {
        Self(i32x4_ne(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_lt(self, r: Self) -> Self {
        Self(i32x4_lt(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_le(self, r: Self) -> Self {
        Self(i32x4_le(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_gt(self, r: Self) -> Self {
        Self(i32x4_gt(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_ge(self, r: Self) -> Self {
        Self(i32x4_ge(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_lt(self, r: Self) -> Self {
        Self(u32x4_lt(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_le(self, r: Self) -> Self {
        Self(u32x4_le(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_gt(self, r: Self) -> Self {
        Self(u32x4_gt(self.0, r.0))
    }

    #[inline(always)]
    pub fn u32_ge(self, r: Self) -> Self {
        Self(u32x4_ge(self.0, r.0))
    }

    #[inline(always)]
    pub fn bit_and_raw(self, r: Self) -> Self {
        Self(v128_and(self.0, r.0))
    }

    #[inline(always)]
    pub fn bit_or_raw(self, r: Self) -> Self {
        Self(v128_or(self.0, r.0))
    }

    #[inline(always)]
    pub fn bit_xor_raw(self, r: Self) -> Self {
        Self(v128_xor(self.0, r.0))
    }

    #[inline(always)]
    pub fn i32_shl_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| (a as i32).wrapping_shl(b) as u32)
    }

    #[inline(always)]
    pub fn i32_shr_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| (a as i32).wrapping_shr(b) as u32)
    }

    #[inline(always)]
    pub fn u32_shr_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a.wrapping_shr(b))
    }

    #[inline(always)]
    pub fn i32_neg(self) -> Self {
        Self(i32x4_neg(self.0))
    }

    #[inline(always)]
    pub fn i32_abs(self) -> Self {
        Self(i32x4_abs(self.0))
    }

    #[inline(always)]
    pub fn i32_sign(self) -> Self {
        self.map_words1(|x| i32_sign_word(x as i32) as u32)
    }

    #[inline(always)]
    pub fn bit_not_raw(self) -> Self {
        Self(v128_not(self.0))
    }

    #[inline(always)]
    pub fn i32_to_f32(self) -> Self {
        Self(f32x4_convert_i32x4(self.0))
    }

    #[inline(always)]
    pub fn u32_to_f32(self) -> Self {
        Self(f32x4_convert_u32x4(self.0))
    }

    #[inline(always)]
    pub fn f32_to_i32(self) -> Self {
        Self(i32x4_trunc_sat_f32x4(self.0))
    }

    #[inline(always)]
    pub fn f32_to_u32(self) -> Self {
        Self(u32x4_trunc_sat_f32x4(self.0))
    }

    #[inline(always)]
    pub fn i32_to_bool(self) -> Self {
        Self(i32x4_ne(self.0, i32x4_splat(0)))
    }

    #[inline(always)]
    pub fn bool_to_i32(self) -> Self {
        Self(v128_and(i32x4_ne(self.0, i32x4_splat(0)), i32x4_splat(1)))
    }
}

/// Scalar port of `sin_fast_v128`: same Cody-Waite reduction and Estrin polynomial with fused
/// multiply-adds, so host and `+relaxed-simd` round identically on the fast range.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn sin_fast_f32(x: f32) -> f32 {
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    // `+ 0.0` turns `k = -0.0` into `+0.0`, so `sin(-0.0)` keeps its sign.
    let k = (x * core::f32::consts::FRAC_1_PI).round_ties_even() + 0.0;
    let mut r = x - k * PI_1;
    r -= k * PI_2;
    r -= k * PI_3;
    let r2 = r * r;
    let r4 = r2 * r2;
    let p = r4.mul_add(C7.mul_add(r2, C5), C3.mul_add(r2, C1));
    let y = r * p;
    f32::from_bits(y.to_bits() ^ (((k as i32) << 31) as u32))
}

/// Scalar port of `cos_fast_v128`: same reduction and Estrin polynomial with fused multiply-adds.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn cos_fast_f32(x: f32) -> f32 {
    const C2: f32 = -0.499_999_9;
    const C4: f32 = 0.041_665_67;
    const C6: f32 = -0.001_386_861_1;
    const C8: f32 = 0.000_023_476_086;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    let k = (x * core::f32::consts::FRAC_1_PI).round_ties_even();
    let mut r = x - k * PI_1;
    r -= k * PI_2;
    r -= k * PI_3;
    let s = r * r;
    let s2 = s * s;
    let p01 = C2.mul_add(s, 1.0);
    let p23 = C6.mul_add(s, C4);
    let p = s2.mul_add(C8.mul_add(s2, p23), p01);
    f32::from_bits(p.to_bits() ^ (((k as i32) << 31) as u32))
}

/// Host `sin`: exact libm below 2 radians, the wasm polynomial up to `TRIG_FAST_LIMIT`, and
/// exact libm past it (also the wasm fallback).
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn host_sin_f32(x: f32) -> f32 {
    if x.abs() > 2.0 && x.abs() <= TRIG_FAST_LIMIT {
        sin_fast_f32(x)
    } else {
        x.sin()
    }
}

/// Host `cos`: the wasm polynomial inside `TRIG_FAST_LIMIT` and exact libm past it.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn host_cos_f32(x: f32) -> f32 {
    if x.abs() <= TRIG_FAST_LIMIT {
        cos_fast_f32(x)
    } else {
        x.cos()
    }
}

/// Scalar port of `log2_pos_fast_v128`: same reduction, coefficients and Estrin grouping, and the
/// same fused multiply-adds as the `+relaxed-simd` build, so host and that build round identically
/// for positive finite input. The baseline `+simd128` build multiplies then adds, so it can differ
/// by two ulp.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn log2_pos_fast_f32(x: f32) -> f32 {
    const BIAS_BITS: i32 = 0x3f35_04f3;
    let bits = x
        .max(f32::MIN_POSITIVE)
        .to_bits()
        .max(f32::MIN_POSITIVE.to_bits());
    let u = bits as i32 - BIAS_BITS;
    let e = (u >> 23) as f32;
    let m = f32::from_bits(((u & 0x007f_ffff) + BIAS_BITS) as u32);
    let f = m - 1.0;
    let f2 = f * f;
    let f4 = f2 * f2;
    let p01 = LOG2_C[1].mul_add(f, LOG2_C[0]);
    let p23 = LOG2_C[3].mul_add(f, LOG2_C[2]);
    let p45 = LOG2_C[5].mul_add(f, LOG2_C[4]);
    let p67 = LOG2_C[7].mul_add(f, LOG2_C[6]);
    let p47 = f2.mul_add(p67, p45);
    let p03 = f2.mul_add(p23, p01);
    let p = f4.mul_add(f4.mul_add(LOG2_C[8], p47), p03);
    f.mul_add(p, e)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[allow(clippy::should_implement_trait)]
impl Lane4 {
    #[inline(always)]
    pub fn splat_f32(v: f32) -> Self {
        Self([v.to_bits(); 4])
    }

    #[inline(always)]
    pub fn from_f32s(a: f32, b: f32, c: f32, d: f32) -> Self {
        Self([a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()])
    }

    #[inline(always)]
    pub fn from_bits(bits: [u32; 4]) -> Self {
        Self(bits)
    }

    #[inline(always)]
    pub fn zero() -> Self {
        Self([0; 4])
    }

    #[inline(always)]
    pub fn all_ones() -> Self {
        Self([u32::MAX; 4])
    }

    #[inline(always)]
    pub fn mask_from_bools(m: [bool; 4]) -> Self {
        Self(m.map(|b| if b { u32::MAX } else { 0 }))
    }

    #[inline(always)]
    pub fn to_f32s(self) -> [f32; 4] {
        self.0.map(f32::from_bits)
    }

    #[inline(always)]
    pub fn to_bits(self) -> [u32; 4] {
        self.0
    }

    #[inline(always)]
    fn map1(self, f: impl Fn(f32) -> f32) -> Self {
        Self(self.to_f32s().map(|x| f(x).to_bits()))
    }

    #[inline(always)]
    fn map2(self, r: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        let (a, b) = (self.to_f32s(), r.to_f32s());
        Self([
            f(a[0], b[0]).to_bits(),
            f(a[1], b[1]).to_bits(),
            f(a[2], b[2]).to_bits(),
            f(a[3], b[3]).to_bits(),
        ])
    }

    #[inline(always)]
    fn cmp2(self, r: Self, f: impl Fn(f32, f32) -> bool) -> Self {
        let (a, b) = (self.to_f32s(), r.to_f32s());
        Self([
            if f(a[0], b[0]) { u32::MAX } else { 0 },
            if f(a[1], b[1]) { u32::MAX } else { 0 },
            if f(a[2], b[2]) { u32::MAX } else { 0 },
            if f(a[3], b[3]) { u32::MAX } else { 0 },
        ])
    }

    #[inline(always)]
    pub fn add(self, r: Self) -> Self {
        self.map2(r, |a, b| a + b)
    }
    #[inline(always)]
    pub fn sub(self, r: Self) -> Self {
        self.map2(r, |a, b| a - b)
    }
    #[inline(always)]
    pub fn mul(self, r: Self) -> Self {
        self.map2(r, |a, b| a * b)
    }
    #[inline(always)]
    pub fn div(self, r: Self) -> Self {
        self.map2(r, |a, b| a / b)
    }
    #[inline(always)]
    pub fn neg(self) -> Self {
        self.map1(|a| -a)
    }
    #[inline(always)]
    pub fn sqrt(self) -> Self {
        self.map1(f32::sqrt)
    }
    #[inline(always)]
    pub fn rsqrt(self) -> Self {
        self.map1(|a| 1.0 / a.sqrt())
    }
    #[inline(always)]
    pub fn abs(self) -> Self {
        self.map1(f32::abs)
    }
    #[inline(always)]
    pub fn floor(self) -> Self {
        self.map1(f32::floor)
    }
    #[inline(always)]
    pub fn ceil(self) -> Self {
        self.map1(f32::ceil)
    }
    #[inline(always)]
    pub fn trunc(self) -> Self {
        self.map1(f32::trunc)
    }
    #[inline(always)]
    pub fn round(self) -> Self {
        self.map1(f32::round_ties_even)
    }
    #[inline(always)]
    pub fn min(self, r: Self) -> Self {
        self.map2(r, |a, b| if b < a { b } else { a })
    }
    #[inline(always)]
    pub fn max(self, r: Self) -> Self {
        self.map2(r, |a, b| if a < b { b } else { a })
    }
    #[inline(always)]
    pub fn lt(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a < b)
    }
    #[inline(always)]
    pub fn le(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a <= b)
    }
    #[inline(always)]
    pub fn gt(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a > b)
    }
    #[inline(always)]
    pub fn ge(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a >= b)
    }
    #[inline(always)]
    pub fn eq(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a == b)
    }
    #[inline(always)]
    pub fn ne(self, r: Self) -> Self {
        self.cmp2(r, |a, b| a != b)
    }

    #[inline(always)]
    pub fn and(self, r: Self) -> Self {
        Self([
            self.0[0] & r.0[0],
            self.0[1] & r.0[1],
            self.0[2] & r.0[2],
            self.0[3] & r.0[3],
        ])
    }

    #[inline(always)]
    pub fn andnot(self, r: Self) -> Self {
        Self([
            self.0[0] & !r.0[0],
            self.0[1] & !r.0[1],
            self.0[2] & !r.0[2],
            self.0[3] & !r.0[3],
        ])
    }

    #[inline(always)]
    pub fn or(self, r: Self) -> Self {
        Self([
            self.0[0] | r.0[0],
            self.0[1] | r.0[1],
            self.0[2] | r.0[2],
            self.0[3] | r.0[3],
        ])
    }

    #[inline(always)]
    pub fn xor(self, r: Self) -> Self {
        Self([
            self.0[0] ^ r.0[0],
            self.0[1] ^ r.0[1],
            self.0[2] ^ r.0[2],
            self.0[3] ^ r.0[3],
        ])
    }

    #[inline(always)]
    pub fn not(self) -> Self {
        Self([!self.0[0], !self.0[1], !self.0[2], !self.0[3]])
    }

    /// `self * b + c` with one rounding, matching `f32x4.relaxed_madd` on `+relaxed-simd`.
    #[inline(always)]
    pub fn mul_add(self, b: Self, c: Self) -> Self {
        let (a, b, c) = (self.to_f32s(), b.to_f32s(), c.to_f32s());
        Self([
            a[0].mul_add(b[0], c[0]).to_bits(),
            a[1].mul_add(b[1], c[1]).to_bits(),
            a[2].mul_add(b[2], c[2]).to_bits(),
            a[3].mul_add(b[3], c[3]).to_bits(),
        ])
    }

    /// `c - self * b` with one rounding, matching `f32x4.relaxed_nmadd` on `+relaxed-simd`.
    #[inline(always)]
    pub fn neg_mul_add(self, b: Self, c: Self) -> Self {
        let (a, b, c) = (self.to_f32s(), b.to_f32s(), c.to_f32s());
        Self([
            (-a[0]).mul_add(b[0], c[0]).to_bits(),
            (-a[1]).mul_add(b[1], c[1]).to_bits(),
            (-a[2]).mul_add(b[2], c[2]).to_bits(),
            (-a[3]).mul_add(b[3], c[3]).to_bits(),
        ])
    }

    /// `self * b - c` with one rounding, matching the `+relaxed-simd` lane path.
    #[inline(always)]
    pub fn mul_sub(self, b: Self, c: Self) -> Self {
        let (a, b, c) = (self.to_f32s(), b.to_f32s(), c.to_f32s());
        Self([
            a[0].mul_add(b[0], -c[0]).to_bits(),
            a[1].mul_add(b[1], -c[1]).to_bits(),
            a[2].mul_add(b[2], -c[2]).to_bits(),
            a[3].mul_add(b[3], -c[3]).to_bits(),
        ])
    }

    #[inline(always)]
    pub fn select(mask: Self, t: Self, f: Self) -> Self {
        Self([
            (t.0[0] & mask.0[0]) | (f.0[0] & !mask.0[0]),
            (t.0[1] & mask.0[1]) | (f.0[1] & !mask.0[1]),
            (t.0[2] & mask.0[2]) | (f.0[2] & !mask.0[2]),
            (t.0[3] & mask.0[3]) | (f.0[3] & !mask.0[3]),
        ])
    }

    /// `mask ? self : 0` per lane, matching the `v128.and` lane path.
    #[inline(always)]
    pub fn mask_zero(self, mask: Self) -> Self {
        self.and(mask)
    }

    #[inline(always)]
    pub fn any_true(self) -> bool {
        (self.0[0] | self.0[1] | self.0[2] | self.0[3]) != 0
    }

    /// Every lane non-zero, matching `i32x4.all_true` (not "a bit set in all four").
    #[inline(always)]
    pub fn all_true(self) -> bool {
        (self.0[0] != 0) & (self.0[1] != 0) & (self.0[2] != 0) & (self.0[3] != 0)
    }

    /// Scalar port of the `vpmovmskb` test, equal to `any_true` for a canonical lane mask.
    #[inline(always)]
    pub fn mask_any(self) -> bool {
        self.any_true()
    }

    /// Scalar port of the `vpmovmskb` test, equal to `all_true` for a canonical lane mask.
    #[inline(always)]
    pub fn mask_all(self) -> bool {
        self.all_true()
    }

    /// Extracts the 4-bit sign mask (`bit i` = MSB of lane `i`; `0..=15` for comparison masks).
    #[inline(always)]
    pub fn bitmask(self) -> u32 {
        (self.0[0] >> 31)
            | ((self.0[1] >> 31) << 1)
            | ((self.0[2] >> 31) << 2)
            | ((self.0[3] >> 31) << 3)
    }

    /// Unpacks four `u8` bytes into `0.0..=255.0` float lanes.
    #[inline(always)]
    pub fn from_u8x4(px: [u8; 4]) -> Self {
        Self::from_f32s(px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32)
    }

    /// Packs four float lanes to `[u8; 4]` with round-to-nearest and the same saturation.
    #[inline(always)]
    pub fn to_u8x4(self) -> [u8; 4] {
        let a = self.to_f32s();
        [
            scalar_to_u8(a[0]),
            scalar_to_u8(a[1]),
            scalar_to_u8(a[2]),
            scalar_to_u8(a[3]),
        ]
    }

    /// Packs four SOA channel quads into interleaved RGBA8 pixels `[TL, TR, BL, BR]`.
    #[inline(always)]
    pub fn pack_rgba8_quad(r: Self, g: Self, b: Self, a: Self) -> [[u8; 4]; 4] {
        let (r, g, b, a) = (r.to_u8x4(), g.to_u8x4(), b.to_u8x4(), a.to_u8x4());
        [
            [r[0], g[0], b[0], a[0]],
            [r[1], g[1], b[1], a[1]],
            [r[2], g[2], b[2], a[2]],
            [r[3], g[3], b[3], a[3]],
        ]
    }

    /// Transposes four 4-lane vectors (4x4 AoS <-> SoA).
    #[inline(always)]
    pub fn transpose4(r: [Self; 4]) -> [Self; 4] {
        [
            Self([r[0].0[0], r[1].0[0], r[2].0[0], r[3].0[0]]),
            Self([r[0].0[1], r[1].0[1], r[2].0[1], r[3].0[1]]),
            Self([r[0].0[2], r[1].0[2], r[2].0[2], r[3].0[2]]),
            Self([r[0].0[3], r[1].0[3], r[2].0[3], r[3].0[3]]),
        ]
    }

    /// Host `sin_cos` calls the same `host_sin_f32`/`host_cos_f32` as `sin`/`cos`, so fused and
    /// separate evaluation stay bit-identical.
    #[inline(always)]
    pub fn sin_cos(self) -> (Self, Self) {
        let x = self.to_f32s();
        (
            Self([
                host_sin_f32(x[0]).to_bits(),
                host_sin_f32(x[1]).to_bits(),
                host_sin_f32(x[2]).to_bits(),
                host_sin_f32(x[3]).to_bits(),
            ]),
            Self([
                host_cos_f32(x[0]).to_bits(),
                host_cos_f32(x[1]).to_bits(),
                host_cos_f32(x[2]).to_bits(),
                host_cos_f32(x[3]).to_bits(),
            ]),
        )
    }

    #[inline(always)]
    pub fn sin(self) -> Self {
        let x = self.to_f32s();
        Self([
            host_sin_f32(x[0]).to_bits(),
            host_sin_f32(x[1]).to_bits(),
            host_sin_f32(x[2]).to_bits(),
            host_sin_f32(x[3]).to_bits(),
        ])
    }

    #[inline(always)]
    pub fn cos(self) -> Self {
        let x = self.to_f32s();
        Self([
            host_cos_f32(x[0]).to_bits(),
            host_cos_f32(x[1]).to_bits(),
            host_cos_f32(x[2]).to_bits(),
            host_cos_f32(x[3]).to_bits(),
        ])
    }
    /// Matches the wasm path's saturation: `>= 127.5` (rounds to exponent 128) -> `+inf`,
    /// `< -126.5` (rounds to exponent -127) -> `0.0`, NaN -> NaN, else `2^x`.
    #[inline(always)]
    pub fn exp2(self) -> Self {
        self.map1(|x| {
            if x.is_nan() {
                x
            } else if x >= 127.5 {
                f32::INFINITY
            } else if x < -126.5 {
                0.0
            } else {
                x.exp2()
            }
        })
    }
    #[inline(always)]
    pub fn exp(self) -> Self {
        self.map1(f32::exp)
    }
    /// Matches the wasm special cases: `NaN` -> `NaN`, `+inf` -> `+inf`, `+-0` -> `-inf`,
    /// negative -> `NaN`; positive input (denormals included) uses the shared polynomial core.
    #[inline(always)]
    pub fn log2(self) -> Self {
        self.map1(|x| {
            if x.is_nan() || x < 0.0 {
                f32::NAN
            } else if x == f32::INFINITY {
                x
            } else if x == 0.0 {
                f32::NEG_INFINITY
            } else {
                log2_pos_fast_f32(x)
            }
        })
    }

    /// Positive-finite `log2` without the IEEE tail; `pow` applies its own edge cases.
    #[inline(always)]
    pub(crate) fn log2_pos_fast(self) -> Self {
        self.map1(|x| {
            if x.is_nan() || x == f32::INFINITY {
                x
            } else {
                log2_pos_fast_f32(x)
            }
        })
    }

    /// Natural log with the same special cases as `log2`.
    #[inline(always)]
    pub fn log(self) -> Self {
        self.map1(|x| {
            if x.is_nan() || x < 0.0 {
                f32::NAN
            } else if x == f32::INFINITY {
                x
            } else if x == 0.0 {
                f32::NEG_INFINITY
            } else {
                x.max(f32::MIN_POSITIVE).ln()
            }
        })
    }

    /// 2x2 quad horizontal derivative: `[TR - TL, TR - TL, BR - BL, BR - BL]`.
    #[inline(always)]
    pub fn dfdx(self) -> Self {
        let a = self.to_f32s();
        let top = a[1] - a[0];
        let bot = a[3] - a[2];
        Self::from_f32s(top, top, bot, bot)
    }

    /// 2x2 quad vertical derivative: `[TL - BL, TR - BR, TL - BL, TR - BR]`; see the wasm lanes.
    #[inline(always)]
    pub fn dfdy(self) -> Self {
        let a = self.to_f32s();
        let left = a[0] - a[2];
        let right = a[1] - a[3];
        Self::from_f32s(left, right, left, right)
    }

    /// `|x - right/left neighbour| + |x - up/down neighbour|`, matching the wasm lanes.
    #[inline(always)]
    pub fn fwidth(self) -> Self {
        let x = self.to_f32s();
        let horiz = [x[1], x[0], x[3], x[2]];
        let vert = [x[2], x[3], x[0], x[1]];
        Self([
            ((x[0] - horiz[0]).abs() + (x[0] - vert[0]).abs()).to_bits(),
            ((x[1] - horiz[1]).abs() + (x[1] - vert[1]).abs()).to_bits(),
            ((x[2] - horiz[2]).abs() + (x[2] - vert[2]).abs()).to_bits(),
            ((x[3] - horiz[3]).abs() + (x[3] - vert[3]).abs()).to_bits(),
        ])
    }

    /// Lane mask of the IEEE sign bit: true for `-0.0` and every value with bit 31 set.
    #[inline(always)]
    pub fn sign_mask(self) -> Self {
        Self(self.0.map(|b| if (b as i32) < 0 { u32::MAX } else { 0 }))
    }

    #[inline(always)]
    pub fn splat_bits(bits: u32) -> Self {
        Self([bits; 4])
    }

    #[inline(always)]
    pub fn splat_i32(v: i32) -> Self {
        Self::splat_bits(v as u32)
    }

    #[inline(always)]
    pub fn splat_u32(v: u32) -> Self {
        Self::splat_bits(v)
    }

    #[inline(always)]
    pub fn to_i32s(self) -> [i32; 4] {
        self.to_bits().map(|b| b as i32)
    }

    #[inline(always)]
    pub fn to_u32s(self) -> [u32; 4] {
        self.to_bits()
    }

    #[inline(always)]
    fn map_words2(self, r: Self, f: impl Fn(u32, u32) -> u32) -> Self {
        Self([
            f(self.0[0], r.0[0]),
            f(self.0[1], r.0[1]),
            f(self.0[2], r.0[2]),
            f(self.0[3], r.0[3]),
        ])
    }

    #[inline(always)]
    fn map_words1(self, f: impl Fn(u32) -> u32) -> Self {
        Self([f(self.0[0]), f(self.0[1]), f(self.0[2]), f(self.0[3])])
    }

    #[inline(always)]
    pub fn i32_add(self, r: Self) -> Self {
        self.map_words2(r, u32::wrapping_add)
    }

    #[inline(always)]
    pub fn i32_sub(self, r: Self) -> Self {
        self.map_words2(r, u32::wrapping_sub)
    }

    #[inline(always)]
    pub fn i32_mul(self, r: Self) -> Self {
        self.map_words2(r, u32::wrapping_mul)
    }

    #[inline(always)]
    pub fn i32_div(self, r: Self) -> Self {
        self.map_words2(r, |a, b| i32_div_word(a as i32, b as i32) as u32)
    }

    #[inline(always)]
    pub fn u32_div(self, r: Self) -> Self {
        self.map_words2(r, u32_div_word)
    }

    #[inline(always)]
    pub fn i32_rem(self, r: Self) -> Self {
        self.map_words2(r, |a, b| i32_rem_word(a as i32, b as i32) as u32)
    }

    #[inline(always)]
    pub fn u32_rem(self, r: Self) -> Self {
        self.map_words2(r, u32_rem_word)
    }

    #[inline(always)]
    pub fn i32_min(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if (a as i32) < (b as i32) { a } else { b })
    }

    #[inline(always)]
    pub fn i32_max(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if (a as i32) > (b as i32) { a } else { b })
    }

    #[inline(always)]
    pub fn u32_min(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a.min(b))
    }

    #[inline(always)]
    pub fn u32_max(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a.max(b))
    }

    #[inline(always)]
    pub fn i32_eq(self, r: Self) -> Self {
        self.map_words2(r, |a, b| {
            if (a as i32) == (b as i32) {
                u32::MAX
            } else {
                0
            }
        })
    }

    #[inline(always)]
    pub fn i32_ne(self, r: Self) -> Self {
        self.map_words2(r, |a, b| {
            if (a as i32) != (b as i32) {
                u32::MAX
            } else {
                0
            }
        })
    }

    #[inline(always)]
    pub fn i32_lt(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if (a as i32) < (b as i32) { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn i32_le(self, r: Self) -> Self {
        self.map_words2(r, |a, b| {
            if (a as i32) <= (b as i32) {
                u32::MAX
            } else {
                0
            }
        })
    }

    #[inline(always)]
    pub fn i32_gt(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if (a as i32) > (b as i32) { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn i32_ge(self, r: Self) -> Self {
        self.map_words2(r, |a, b| {
            if (a as i32) >= (b as i32) {
                u32::MAX
            } else {
                0
            }
        })
    }

    #[inline(always)]
    pub fn u32_lt(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if a < b { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn u32_le(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if a <= b { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn u32_gt(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if a > b { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn u32_ge(self, r: Self) -> Self {
        self.map_words2(r, |a, b| if a >= b { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn bit_and_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a & b)
    }

    #[inline(always)]
    pub fn bit_or_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a | b)
    }

    #[inline(always)]
    pub fn bit_xor_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a ^ b)
    }

    #[inline(always)]
    pub fn i32_shl_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| (a as i32).wrapping_shl(b) as u32)
    }

    #[inline(always)]
    pub fn i32_shr_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| (a as i32).wrapping_shr(b) as u32)
    }

    #[inline(always)]
    pub fn u32_shr_raw(self, r: Self) -> Self {
        self.map_words2(r, |a, b| a.wrapping_shr(b))
    }

    #[inline(always)]
    pub fn i32_neg(self) -> Self {
        self.map_words1(|a| (a as i32).wrapping_neg() as u32)
    }

    #[inline(always)]
    pub fn i32_abs(self) -> Self {
        self.map_words1(|a| (a as i32).wrapping_abs() as u32)
    }

    #[inline(always)]
    pub fn i32_sign(self) -> Self {
        self.map_words1(|x| i32_sign_word(x as i32) as u32)
    }

    #[inline(always)]
    pub fn bit_not_raw(self) -> Self {
        self.map_words1(|a| !a)
    }

    #[inline(always)]
    pub fn i32_to_f32(self) -> Self {
        Self([
            (self.0[0] as i32 as f32).to_bits(),
            (self.0[1] as i32 as f32).to_bits(),
            (self.0[2] as i32 as f32).to_bits(),
            (self.0[3] as i32 as f32).to_bits(),
        ])
    }

    #[inline(always)]
    pub fn u32_to_f32(self) -> Self {
        Self([
            (self.0[0] as f32).to_bits(),
            (self.0[1] as f32).to_bits(),
            (self.0[2] as f32).to_bits(),
            (self.0[3] as f32).to_bits(),
        ])
    }

    #[inline(always)]
    pub fn f32_to_i32(self) -> Self {
        Self(self.0.map(|b| (f32::from_bits(b) as i32) as u32))
    }

    #[inline(always)]
    pub fn f32_to_u32(self) -> Self {
        Self(self.0.map(|b| f32::from_bits(b) as u32))
    }

    #[inline(always)]
    pub fn i32_to_bool(self) -> Self {
        self.map_words1(|x| if x != 0 { u32::MAX } else { 0 })
    }

    #[inline(always)]
    pub fn bool_to_i32(self) -> Self {
        self.map_words1(|x| u32::from(x != 0))
    }
}

impl Lane4 {
    /// Packs the quad's two rows into little-endian `u64`s: `[TL|TR, BL|BR]`.
    #[inline(always)]
    pub fn pack_rgba8_rows(r: Self, g: Self, b: Self, a: Self) -> [u64; 2] {
        let [p0, p1, p2, p3] = Self::pack_rgba8_quad(r, g, b, a);
        [
            u64::from_le_bytes([p0[0], p0[1], p0[2], p0[3], p1[0], p1[1], p1[2], p1[3]]),
            u64::from_le_bytes([p2[0], p2[1], p2[2], p2[3], p3[0], p3[1], p3[2], p3[3]]),
        ]
    }

    /// GLSL `fract`: `x - floor(x)`, capped below 1.0 so a tiny negative cannot round up.
    #[inline(always)]
    pub fn fract(self) -> Self {
        bound_min(
            Self::splat_f32(f32::from_bits(0x3F7F_FFFF)),
            self.sub(self.floor()),
        )
    }

    #[inline(always)]
    pub fn tan(self) -> Self {
        let (s, c) = self.sin_cos();
        s.div(c)
    }

    #[inline(always)]
    pub fn pow(self, exp: Self) -> Self {
        let zero = Self::zero();
        let exp_zero = exp.eq(zero);
        let is_zero = self.le(zero);
        // `log2_pos_fast` keeps `+inf`/NaN, so only `x^0` and `x <= 0` need fixups here.
        let raw = self.log2_pos_fast().mul(exp).exp2();
        Self::select(
            exp_zero,
            Self::splat_f32(1.0),
            Self::select(is_zero, zero, raw),
        )
    }

    /// Polynomial `atan(z)` on `[0, 1]` (Abramowitz & Stegun 4.4.49, Estrin form), max error
    /// ~1.2e-5.
    #[inline(always)]
    fn atan_unit(z: Self) -> Self {
        let z2 = z.mul(z);
        let z4 = z2.mul(z2);
        let p01 = Self::splat_f32(-0.330_299_5).mul_add(z2, Self::splat_f32(0.999_866));
        let p23 = Self::splat_f32(-0.085_133).mul_add(z2, Self::splat_f32(0.180_141));
        let p = z4.mul_add(Self::splat_f32(0.020_835_1).mul_add(z4, p23), p01);
        p.mul(z)
    }

    /// Four-quadrant `atan2(y, x)` without branches; signed zeros follow IEEE.
    #[inline(always)]
    pub fn atan2(self, x: Self) -> Self {
        let ay = self.abs();
        let ax = x.abs();
        let swap = ay.gt(ax);
        let num = Self::select(swap, ax, ay);
        let den = bound_max(
            Self::splat_f32(f32::MIN_POSITIVE),
            Self::select(swap, ay, ax),
        );
        let mut r = Self::atan_unit(num.div(den));
        r = Self::select(swap, Self::splat_f32(FRAC_PI_2).sub(r), r);
        // Sign-bit tests, not `< 0`, so `-0.0` takes the negative quadrant and keeps its sign.
        r = Self::select(x.sign_mask(), Self::splat_f32(PI).sub(r), r);
        Self::select(self.sign_mask(), r.neg(), r)
    }

    #[inline(always)]
    pub fn atan(self) -> Self {
        let a = self.abs();
        let one = Self::splat_f32(1.0);
        let swap = a.gt(one);
        let num = Self::select(swap, one, a);
        // `swap` implies `a > 1`, so the selected denominator is always `>= 1` and nonzero.
        let den = Self::select(swap, a, one);
        let mut r = Self::atan_unit(num.div(den));
        r = Self::select(swap, Self::splat_f32(FRAC_PI_2).sub(r), r);
        Self::select(self.sign_mask(), r.neg(), r)
    }

    #[inline(always)]
    pub fn asin(self) -> Self {
        let ay = self.abs();
        let a = bound_min(Self::splat_f32(1.0), ay);
        // `(1 - |x|) * (1 + |x|)` is exact near `+-1`, where `1 - x * x` cancels.
        let den = Self::splat_f32(1.0)
            .sub(a)
            .mul(Self::splat_f32(1.0).add(a))
            .sqrt();
        // `atan2(self, den)` with `den >= 0`: no negative-`x` quadrant to apply.
        let swap = ay.gt(den);
        let num = Self::select(swap, den, ay);
        // `swap` implies `ay > 1/sqrt(2)`, and otherwise `den >= 2^-12`, so the quotient
        // denominator never underflows.
        let den = Self::select(swap, ay, den);
        let mut r = Self::atan_unit(num.div(den));
        r = Self::select(swap, Self::splat_f32(FRAC_PI_2).sub(r), r);
        Self::select(self.sign_mask(), r.neg(), r)
    }

    #[inline(always)]
    pub fn acos(self) -> Self {
        Self::splat_f32(FRAC_PI_2).sub(self.asin())
    }

    /// `sinh` from one `exp`: `exp(-|x|)` is the reciprocal of `exp(|x|)`, so `|x| > 88`
    /// saturates to `+-inf` instead of losing the magnitude to an underflowed zero.
    #[inline(always)]
    pub fn sinh(self) -> Self {
        let ep = self.abs().exp();
        let em = Self::splat_f32(1.0).div(ep);
        let r = ep.sub(em).mul(Self::splat_f32(0.5));
        Self::select(self.sign_mask(), r.neg(), r)
    }

    /// `cosh` from one `exp`, with the same magnitude and overflow behavior as `sinh`.
    #[inline(always)]
    pub fn cosh(self) -> Self {
        let ep = self.abs().exp();
        let em = Self::splat_f32(1.0).div(ep);
        ep.add(em).mul(Self::splat_f32(0.5))
    }

    #[inline(always)]
    pub fn tanh(self) -> Self {
        let c = bound_min(Self::splat_f32(9.0), bound_max(Self::splat_f32(-9.0), self));
        // `2 * LOG2_E` is exact in `f32` (exponent + 1), so this rounds like `c * 2` then `exp`.
        let e2 = c
            .mul(Self::splat_f32(2.0 * core::f32::consts::LOG2_E))
            .exp2();
        let one = Self::splat_f32(1.0);
        e2.sub(one).div(e2.add(one))
    }

    #[inline(always)]
    pub fn sign(self) -> Self {
        let zero = Self::zero();
        let pos = Self::splat_f32(1.0).mask_zero(self.gt(zero));
        Self::select(self.lt(zero), Self::splat_f32(-1.0), pos)
    }

    /// Bitwise int ops over float-encoded ints (`f32 -> i32 -> op -> f32`).
    #[inline(always)]
    pub fn int_binop(self, r: Self, f: impl Fn(i32, i32) -> i32) -> Self {
        let (a, b) = (self.to_f32s(), r.to_f32s());
        Self::from_f32s(
            f(int_bits(a[0]), int_bits(b[0])) as f32,
            f(int_bits(a[1]), int_bits(b[1])) as f32,
            f(int_bits(a[2]), int_bits(b[2])) as f32,
            f(int_bits(a[3]), int_bits(b[3])) as f32,
        )
    }
}

/// Scalar port of the wasm byte pack: NaN clamps to 0 through the saturating `as u8` cast,
/// and the `[0, 1]` clamp matches the saturating `to_u8x4_i32` conversion bit for bit.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn scalar_to_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    (c * 255.0 + 0.5) as u8
}

/// `f32 -> i64 -> i32`: values in `[2^31, 2^32)` keep their low 32 two's-complement bits
/// instead of saturating at `i32::MAX`; non-finite lanes become 0.
#[inline(always)]
fn int_bits(v: f32) -> i32 {
    if v.is_finite() {
        (v as i64) as i32
    } else {
        0
    }
}

/// Division by zero yields 0; `i32::MIN / -1` wraps to `i32::MIN` instead of trapping.
#[inline(always)]
fn i32_div_word(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else if a == i32::MIN && b == -1 {
        i32::MIN
    } else {
        a / b
    }
}

/// Division by zero yields 0 for unsigned division.
#[inline(always)]
fn u32_div_word(a: u32, b: u32) -> u32 {
    a.checked_div(b).unwrap_or(0)
}

/// Remainder by zero yields 0; `i32::MIN % -1` yields 0 instead of trapping.
#[inline(always)]
fn i32_rem_word(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_rem(b)
    }
}

/// Remainder by zero yields 0 for unsigned remainder.
#[inline(always)]
fn u32_rem_word(a: u32, b: u32) -> u32 {
    a.checked_rem(b).unwrap_or(0)
}

#[inline(always)]
fn i32_sign_word(x: i32) -> i32 {
    if x > 0 {
        1
    } else if x < 0 {
        -1
    } else {
        0
    }
}

#[allow(clippy::should_implement_trait)]
impl Lane16 {
    #[inline(always)]
    pub fn splat_f32(v: f32) -> Self {
        Self([Lane4::splat_f32(v); 4])
    }

    #[inline(always)]
    pub fn splat_i32(v: i32) -> Self {
        Self([Lane4::splat_i32(v); 4])
    }

    #[inline(always)]
    pub fn splat_u32(v: u32) -> Self {
        Self([Lane4::splat_u32(v); 4])
    }

    #[inline(always)]
    pub fn zero() -> Self {
        Self([Lane4::zero(); 4])
    }

    #[inline(always)]
    pub fn all_ones() -> Self {
        Self([Lane4::all_ones(); 4])
    }

    #[inline(always)]
    pub fn from_array(v: [f32; 16]) -> Self {
        Self([
            Lane4::from_f32s(v[0], v[1], v[2], v[3]),
            Lane4::from_f32s(v[4], v[5], v[6], v[7]),
            Lane4::from_f32s(v[8], v[9], v[10], v[11]),
            Lane4::from_f32s(v[12], v[13], v[14], v[15]),
        ])
    }

    #[inline(always)]
    pub fn to_array(self) -> [f32; 16] {
        let a = self.0[0].to_f32s();
        let b = self.0[1].to_f32s();
        let c = self.0[2].to_f32s();
        let d = self.0[3].to_f32s();
        [
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ]
    }

    #[inline(always)]
    pub fn to_i32_array(self) -> [i32; 16] {
        let a = self.0[0].to_i32s();
        let b = self.0[1].to_i32s();
        let c = self.0[2].to_i32s();
        let d = self.0[3].to_i32s();
        [
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ]
    }

    #[inline(always)]
    pub fn to_u32_array(self) -> [u32; 16] {
        let a = self.0[0].to_u32s();
        let b = self.0[1].to_u32s();
        let c = self.0[2].to_u32s();
        let d = self.0[3].to_u32s();
        [
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ]
    }

    #[inline(always)]
    pub fn map1(self, f: impl Fn(Lane4) -> Lane4) -> Self {
        Self([f(self.0[0]), f(self.0[1]), f(self.0[2]), f(self.0[3])])
    }

    #[inline(always)]
    pub fn map2(self, r: Self, f: impl Fn(Lane4, Lane4) -> Lane4) -> Self {
        Self([
            f(self.0[0], r.0[0]),
            f(self.0[1], r.0[1]),
            f(self.0[2], r.0[2]),
            f(self.0[3], r.0[3]),
        ])
    }

    #[inline(always)]
    pub fn add(self, r: Self) -> Self {
        self.map2(r, Lane4::add)
    }
    #[inline(always)]
    pub fn sub(self, r: Self) -> Self {
        self.map2(r, Lane4::sub)
    }
    #[inline(always)]
    pub fn mul(self, r: Self) -> Self {
        self.map2(r, Lane4::mul)
    }
    #[inline(always)]
    pub fn div(self, r: Self) -> Self {
        self.map2(r, Lane4::div)
    }
    #[inline(always)]
    pub fn neg(self) -> Self {
        self.map1(Lane4::neg)
    }
    #[inline(always)]
    pub fn sqrt(self) -> Self {
        self.map1(Lane4::sqrt)
    }
    #[inline(always)]
    pub fn rsqrt(self) -> Self {
        self.map1(Lane4::rsqrt)
    }
    #[inline(always)]
    pub fn abs(self) -> Self {
        self.map1(Lane4::abs)
    }
    #[inline(always)]
    pub fn floor(self) -> Self {
        self.map1(Lane4::floor)
    }
    #[inline(always)]
    pub fn ceil(self) -> Self {
        self.map1(Lane4::ceil)
    }
    #[inline(always)]
    pub fn trunc(self) -> Self {
        self.map1(Lane4::trunc)
    }
    #[inline(always)]
    pub fn round(self) -> Self {
        self.map1(Lane4::round)
    }
    #[inline(always)]
    pub fn fract(self) -> Self {
        self.map1(Lane4::fract)
    }
    #[inline(always)]
    pub fn sign(self) -> Self {
        self.map1(Lane4::sign)
    }
    #[inline(always)]
    pub fn min(self, r: Self) -> Self {
        self.map2(r, Lane4::min)
    }
    #[inline(always)]
    pub fn max(self, r: Self) -> Self {
        self.map2(r, Lane4::max)
    }
    #[inline(always)]
    pub fn lt(self, r: Self) -> Self {
        self.map2(r, Lane4::lt)
    }
    #[inline(always)]
    pub fn le(self, r: Self) -> Self {
        self.map2(r, Lane4::le)
    }
    #[inline(always)]
    pub fn gt(self, r: Self) -> Self {
        self.map2(r, Lane4::gt)
    }
    #[inline(always)]
    pub fn ge(self, r: Self) -> Self {
        self.map2(r, Lane4::ge)
    }
    #[inline(always)]
    pub fn eq(self, r: Self) -> Self {
        self.map2(r, Lane4::eq)
    }
    #[inline(always)]
    pub fn ne(self, r: Self) -> Self {
        self.map2(r, Lane4::ne)
    }
    #[inline(always)]
    pub fn and(self, r: Self) -> Self {
        self.map2(r, Lane4::and)
    }
    #[inline(always)]
    pub fn andnot(self, r: Self) -> Self {
        self.map2(r, Lane4::andnot)
    }
    #[inline(always)]
    pub fn or(self, r: Self) -> Self {
        self.map2(r, Lane4::or)
    }
    #[inline(always)]
    pub fn xor(self, r: Self) -> Self {
        self.map2(r, Lane4::xor)
    }
    #[inline(always)]
    pub fn not(self) -> Self {
        self.map1(Lane4::not)
    }
    #[inline(always)]
    pub fn i32_add(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_add)
    }
    #[inline(always)]
    pub fn i32_sub(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_sub)
    }
    #[inline(always)]
    pub fn i32_mul(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_mul)
    }
    #[inline(always)]
    pub fn i32_div(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_div)
    }
    #[inline(always)]
    pub fn u32_div(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_div)
    }
    #[inline(always)]
    pub fn i32_rem(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_rem)
    }
    #[inline(always)]
    pub fn u32_rem(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_rem)
    }
    #[inline(always)]
    pub fn i32_min(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_min)
    }
    #[inline(always)]
    pub fn i32_max(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_max)
    }
    #[inline(always)]
    pub fn u32_min(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_min)
    }
    #[inline(always)]
    pub fn u32_max(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_max)
    }
    #[inline(always)]
    pub fn i32_eq(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_eq)
    }
    #[inline(always)]
    pub fn i32_ne(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_ne)
    }
    #[inline(always)]
    pub fn i32_lt(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_lt)
    }
    #[inline(always)]
    pub fn i32_le(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_le)
    }
    #[inline(always)]
    pub fn i32_gt(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_gt)
    }
    #[inline(always)]
    pub fn i32_ge(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_ge)
    }
    #[inline(always)]
    pub fn u32_lt(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_lt)
    }
    #[inline(always)]
    pub fn u32_le(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_le)
    }
    #[inline(always)]
    pub fn u32_gt(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_gt)
    }
    #[inline(always)]
    pub fn u32_ge(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_ge)
    }
    #[inline(always)]
    pub fn bit_and_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::bit_and_raw)
    }
    #[inline(always)]
    pub fn bit_or_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::bit_or_raw)
    }
    #[inline(always)]
    pub fn bit_xor_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::bit_xor_raw)
    }
    #[inline(always)]
    pub fn i32_shl_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_shl_raw)
    }
    #[inline(always)]
    pub fn i32_shr_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::i32_shr_raw)
    }
    #[inline(always)]
    pub fn u32_shr_raw(self, r: Self) -> Self {
        self.map2(r, Lane4::u32_shr_raw)
    }
    #[inline(always)]
    pub fn i32_neg(self) -> Self {
        self.map1(Lane4::i32_neg)
    }
    #[inline(always)]
    pub fn i32_abs(self) -> Self {
        self.map1(Lane4::i32_abs)
    }
    #[inline(always)]
    pub fn i32_sign(self) -> Self {
        self.map1(Lane4::i32_sign)
    }
    #[inline(always)]
    pub fn bit_not_raw(self) -> Self {
        self.map1(Lane4::bit_not_raw)
    }
    #[inline(always)]
    pub fn i32_to_f32(self) -> Self {
        self.map1(Lane4::i32_to_f32)
    }
    #[inline(always)]
    pub fn u32_to_f32(self) -> Self {
        self.map1(Lane4::u32_to_f32)
    }
    #[inline(always)]
    pub fn f32_to_i32(self) -> Self {
        self.map1(Lane4::f32_to_i32)
    }
    #[inline(always)]
    pub fn f32_to_u32(self) -> Self {
        self.map1(Lane4::f32_to_u32)
    }
    #[inline(always)]
    pub fn i32_to_bool(self) -> Self {
        self.map1(Lane4::i32_to_bool)
    }
    #[inline(always)]
    pub fn bool_to_i32(self) -> Self {
        self.map1(Lane4::bool_to_i32)
    }
    /// `self * r + c` per quad, fused on `+relaxed-simd`; see `Lane4::mul_add`.
    #[inline(always)]
    pub fn mul_add(self, r: Self, c: Self) -> Self {
        Self([
            self.0[0].mul_add(r.0[0], c.0[0]),
            self.0[1].mul_add(r.0[1], c.0[1]),
            self.0[2].mul_add(r.0[2], c.0[2]),
            self.0[3].mul_add(r.0[3], c.0[3]),
        ])
    }
    /// `c - self * r` per quad, fused on `+relaxed-simd`; see `Lane4::neg_mul_add`.
    #[inline(always)]
    pub fn neg_mul_add(self, r: Self, c: Self) -> Self {
        Self([
            self.0[0].neg_mul_add(r.0[0], c.0[0]),
            self.0[1].neg_mul_add(r.0[1], c.0[1]),
            self.0[2].neg_mul_add(r.0[2], c.0[2]),
            self.0[3].neg_mul_add(r.0[3], c.0[3]),
        ])
    }
    /// `self * r - c` per quad, fused on `+relaxed-simd`; see `Lane4::mul_sub`.
    #[inline(always)]
    pub fn mul_sub(self, r: Self, c: Self) -> Self {
        Self([
            self.0[0].mul_sub(r.0[0], c.0[0]),
            self.0[1].mul_sub(r.0[1], c.0[1]),
            self.0[2].mul_sub(r.0[2], c.0[2]),
            self.0[3].mul_sub(r.0[3], c.0[3]),
        ])
    }
    #[inline(always)]
    pub fn dfdx(self) -> Self {
        self.map1(Lane4::dfdx)
    }
    #[inline(always)]
    pub fn dfdy(self) -> Self {
        self.map1(Lane4::dfdy)
    }
    #[inline(always)]
    pub fn fwidth(self) -> Self {
        self.map1(Lane4::fwidth)
    }
    #[inline(always)]
    pub fn sin(self) -> Self {
        self.map1(Lane4::sin)
    }
    #[inline(always)]
    pub fn cos(self) -> Self {
        self.map1(Lane4::cos)
    }
    #[inline(always)]
    pub fn tan(self) -> Self {
        self.map1(Lane4::tan)
    }
    #[inline(always)]
    pub fn asin(self) -> Self {
        self.map1(Lane4::asin)
    }
    #[inline(always)]
    pub fn acos(self) -> Self {
        self.map1(Lane4::acos)
    }
    #[inline(always)]
    pub fn atan(self) -> Self {
        self.map1(Lane4::atan)
    }
    #[inline(always)]
    pub fn atan2(self, x: Self) -> Self {
        self.map2(x, Lane4::atan2)
    }
    #[inline(always)]
    pub fn sinh(self) -> Self {
        self.map1(Lane4::sinh)
    }
    #[inline(always)]
    pub fn cosh(self) -> Self {
        self.map1(Lane4::cosh)
    }
    #[inline(always)]
    pub fn tanh(self) -> Self {
        self.map1(Lane4::tanh)
    }
    #[inline(always)]
    pub fn exp(self) -> Self {
        self.map1(Lane4::exp)
    }
    #[inline(always)]
    pub fn exp2(self) -> Self {
        self.map1(Lane4::exp2)
    }
    #[inline(always)]
    pub fn log(self) -> Self {
        self.map1(Lane4::log)
    }
    #[inline(always)]
    pub fn log2(self) -> Self {
        self.map1(Lane4::log2)
    }
    #[inline(always)]
    pub fn pow(self, e: Self) -> Self {
        self.map2(e, Lane4::pow)
    }

    #[inline(always)]
    pub fn sin_cos(self) -> (Self, Self) {
        let (s0, c0) = self.0[0].sin_cos();
        let (s1, c1) = self.0[1].sin_cos();
        let (s2, c2) = self.0[2].sin_cos();
        let (s3, c3) = self.0[3].sin_cos();
        (Self([s0, s1, s2, s3]), Self([c0, c1, c2, c3]))
    }

    #[inline(always)]
    pub fn select(mask: Self, t: Self, f: Self) -> Self {
        Self([
            Lane4::select(mask.0[0], t.0[0], f.0[0]),
            Lane4::select(mask.0[1], t.0[1], f.0[1]),
            Lane4::select(mask.0[2], t.0[2], f.0[2]),
            Lane4::select(mask.0[3], t.0[3], f.0[3]),
        ])
    }

    #[inline(always)]
    pub fn any_true(self) -> bool {
        let lo = self.0[0].or(self.0[1]);
        let hi = self.0[2].or(self.0[3]);
        lo.or(hi).any_true()
    }

    #[inline(always)]
    pub fn all_true(self) -> bool {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let zero = i32x4_splat(0);
            let z0 = i32x4_eq(self.0[0].0, zero);
            let z1 = i32x4_eq(self.0[1].0, zero);
            let z2 = i32x4_eq(self.0[2].0, zero);
            let z3 = i32x4_eq(self.0[3].0, zero);
            let zeros = v128_or(v128_or(z0, z1), v128_or(z2, z3));
            i8x16_bitmask(zeros) == 0
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            self.0[0].all_true()
                & self.0[1].all_true()
                & self.0[2].all_true()
                & self.0[3].all_true()
        }
    }

    /// Any lane with bit 7 set in any quad: three `vpor` then one `vpmovmskb`, no branches,
    /// where `any_true` is twenty ops and four branches. Canonical lane masks only.
    #[inline(always)]
    pub fn mask_any(self) -> bool {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let lo = v128_or(self.0[0].0, self.0[1].0);
            let hi = v128_or(self.0[2].0, self.0[3].0);
            i8x16_bitmask(v128_or(lo, hi)) != 0
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            self.any_true()
        }
    }

    /// All four quads fully active: three `vpand` then one `vpmovmskb`, no branches, where
    /// `all_true` is twenty-four ops and four branches. Canonical lane masks only.
    #[inline(always)]
    pub fn mask_all(self) -> bool {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let lo = v128_and(self.0[0].0, self.0[1].0);
            let hi = v128_and(self.0[2].0, self.0[3].0);
            i8x16_bitmask(v128_and(lo, hi)) == 0xffff
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            self.all_true()
        }
    }

    /// Active quads as a 4-bit mask (`bit q` = quad `q` has a lane with bit 7 set): four
    /// `vpmovmskb`, arithmetic nonzero tests and shifts, no branches.
    #[inline(always)]
    pub fn quad_mask(self) -> u8 {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let bit = |m: u16| ((u32::from(m) + 0xffff) >> 16) as u8;
            bit(i8x16_bitmask(self.0[0].0))
                | (bit(i8x16_bitmask(self.0[1].0)) << 1)
                | (bit(i8x16_bitmask(self.0[2].0)) << 2)
                | (bit(i8x16_bitmask(self.0[3].0)) << 3)
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            (self.0[0].mask_any() as u8)
                | ((self.0[1].mask_any() as u8) << 1)
                | ((self.0[2].mask_any() as u8) << 2)
                | ((self.0[3].mask_any() as u8) << 3)
        }
    }

    /// `mask ? self : 0` per quad; see `Lane4::mask_zero`.
    #[inline(always)]
    pub fn mask_zero(self, mask: Self) -> Self {
        self.map2(mask, Lane4::mask_zero)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quad_derivatives_exact() {
        // Quad values: TL=1, TR=2, BL=6, BR=9 -> dx=[1,1,3,3], dy=[-5,-7,-5,-7].
        let q = Lane4::from_f32s(1.0, 2.0, 6.0, 9.0);
        assert_eq!(q.dfdx().to_f32s(), [1.0, 1.0, 3.0, 3.0]);
        assert_eq!(q.dfdy().to_f32s(), [-5.0, -7.0, -5.0, -7.0]);
        assert_eq!(q.fwidth().to_f32s(), [6.0, 8.0, 8.0, 10.0]);
        // `gl_FragCoord.y` is higher in the top lanes, so `dFdy` is `+1.0`, not `-1.0`.
        let coord_y = Lane4::from_f32s(10.5, 10.5, 9.5, 9.5);
        assert_eq!(coord_y.dfdy().to_f32s(), [1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn transcendental_accuracy() {
        let xs = Lane4::from_f32s(-2.5, -0.3, 0.7, 3.1);
        let ys = Lane4::from_f32s(1.2, -0.8, 0.5, -2.0);
        let a2 = ys.atan2(xs).to_f32s();
        for (i, (&actual, (&y, &x))) in a2
            .iter()
            .zip(ys.to_f32s().iter().zip(xs.to_f32s().iter()))
            .enumerate()
        {
            let expected = y.atan2(x);
            assert!(
                (actual - expected).abs() < 2e-4,
                "atan2 lane {i}: {actual} vs {expected}"
            );
        }
        let p = Lane4::from_f32s(0.0, 0.5, 2.0, 3.5).pow(Lane4::from_f32s(0.0, 2.0, 3.0, 1.5));
        let pv = p.to_f32s();
        assert!((pv[0] - 1.0).abs() < 1e-4);
        assert!((pv[1] - 0.25).abs() < 1e-4);
        assert!((pv[2] - 8.0).abs() < 1e-3);
        assert!((pv[3] - 3.5f32.powf(1.5)).abs() < 1e-3);
    }

    #[test]
    fn min_max_follow_glsl_operand_order() {
        // GLSL `min(x, y)` is `y < x ? y : x`, so a NaN second operand loses to the first.
        let nan = Lane4::splat_f32(f32::NAN);
        let one = Lane4::splat_f32(1.0);
        assert!(nan.min(one).to_f32s()[0].is_nan());
        assert_eq!(one.min(nan).to_f32s(), [1.0; 4]);
        assert!(nan.max(one).to_f32s()[0].is_nan());
        assert_eq!(one.max(nan).to_f32s(), [1.0; 4]);
        // Ties keep the first operand, so `-0.0` survives `max(-0.0, 0.0)`.
        let neg_zero = Lane4::splat_f32(-0.0);
        assert_eq!(
            neg_zero.max(Lane4::zero()).to_bits(),
            [(-0.0f32).to_bits(); 4]
        );
        assert_eq!(Lane4::zero().min(neg_zero).to_bits(), [0; 4]);
    }

    #[test]
    fn all_true_requires_every_lane_nonzero() {
        // `i32x4.all_true` tests each lane separately, not "a bit common to all lanes".
        assert!(Lane4::from_bits([1, 2, 4, 8]).all_true());
        assert!(!Lane4::from_bits([1, 2, 0, 8]).all_true());
        assert!(Lane4::from_bits([0, 0, 0, 8]).any_true());
        assert!(!Lane4::zero().any_true());
        assert!(!Lane4::zero().all_true());
    }

    #[test]
    fn to_u8x4_maps_nan_and_infinities() {
        let v = Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0);
        assert_eq!(v.to_u8x4(), [0, 255, 0, 255]);
        assert_eq!(Lane4::zero().to_u8x4(), [0; 4]);
        assert_eq!(Lane4::splat_f32(1.0).to_u8x4(), [255; 4]);
    }

    /// The SIMD quad pack must stay bit-identical to `to_u8x4` and the scalar formula.
    #[test]
    fn pack_rgba8_quad_matches_to_u8x4_bit_for_bit() {
        fn check(v: [[f32; 4]; 4]) {
            let lanes = v.map(|c| Lane4::from_f32s(c[0], c[1], c[2], c[3]));
            let got = Lane4::pack_rgba8_quad(lanes[0], lanes[1], lanes[2], lanes[3]);
            let want: [[u8; 4]; 4] = core::array::from_fn(|i| {
                core::array::from_fn(|c| {
                    let x = v[c][i];
                    if x.is_nan() {
                        0
                    } else {
                        (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
                    }
                })
            });
            let via: [[u8; 4]; 4] = core::array::from_fn(|i| {
                [
                    lanes[0].to_u8x4()[i],
                    lanes[1].to_u8x4()[i],
                    lanes[2].to_u8x4()[i],
                    lanes[3].to_u8x4()[i],
                ]
            });
            assert_eq!(got, want, "input {v:?}");
            assert_eq!(got, via, "input {v:?}");
            let rows = Lane4::pack_rgba8_rows(lanes[0], lanes[1], lanes[2], lanes[3]);
            for (r, [i, j]) in rows.iter().zip([[0, 1], [2, 3]]) {
                assert_eq!(&r.to_le_bytes()[..4], &got[i]);
                assert_eq!(&r.to_le_bytes()[4..], &got[j]);
            }
        }
        check([
            [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -0.0],
            [0.0, 0.5 / 255.0, 1.0, 2.0],
            [-1.0, 0.25, 0.75, 1000.0],
            [-0.0, f32::MIN_POSITIVE, 0.999, 0.001],
        ]);
        let mut seed = 0x1234_5678u32;
        for _ in 0..1000 {
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                f32::from_bits(seed)
            };
            check([
                [next(), next(), next(), next()],
                [next(), next(), next(), next()],
                [next(), next(), next(), next()],
                [next(), next(), next(), next()],
            ]);
        }
    }

    #[test]
    fn pow_edge_cases_are_exact() {
        // `0^0`, `0^y`, `x^0` and `x^1` stay exact after dropping `pow`'s own clamp.
        let p = Lane4::from_f32s(0.0, 0.0, 2.0, -1.0).pow(Lane4::from_f32s(0.0, 3.0, 1.0, 2.0));
        assert_eq!(p.to_f32s(), [1.0, 0.0, 2.0, 0.0]);
        // A zero base must not leak the `MIN_POSITIVE` clamp into the result.
        let zeros = Lane4::from_f32s(0.0, 0.0, 0.0, 0.0);
        assert_eq!(zeros.pow(Lane4::splat_f32(0.5)).to_bits(), [0; 4]);
    }

    #[test]
    fn rsqrt_is_exact_reciprocal_sqrt() {
        // Relative error must stay under 1e-6 across twelve decades.
        for i in 0..=72 {
            let x = 10f32.powf(-6.0 + 12.0 * i as f32 / 72.0);
            let got = Lane4::splat_f32(x).rsqrt().to_f32s()[0];
            let want = 1.0 / x.sqrt();
            assert!(
                (got - want).abs() <= 1e-6 * want,
                "rsqrt({x:e}) = {got:e}, want {want:e}"
            );
        }
        // Zero inverts to infinity; NaN and negatives stay NaN.
        let edge = Lane4::from_f32s(0.0, -0.0, f32::NAN, -1.0)
            .rsqrt()
            .to_f32s();
        assert_eq!(edge[0], f32::INFINITY);
        assert_eq!(edge[1], f32::NEG_INFINITY);
        assert!(edge[2].is_nan() && edge[3].is_nan());
    }

    #[test]
    fn exp2_saturates_and_propagates_nan() {
        // Overflow to `+inf` at 2^128; underflow to `0.0` below the smallest normal.
        let over = Lane4::from_f32s(128.0, 200.0, f32::INFINITY, 127.0)
            .exp2()
            .to_f32s();
        assert_eq!(over[0], f32::INFINITY);
        assert_eq!(over[1], f32::INFINITY);
        assert_eq!(over[2], f32::INFINITY);
        assert!(over[3].is_finite() && over[3] > 1.0e38);
        let under = Lane4::from_f32s(-130.0, -1000.0, f32::NEG_INFINITY, -127.0)
            .exp2()
            .to_f32s();
        assert_eq!(under[0], 0.0);
        assert_eq!(under[1], 0.0);
        assert_eq!(under[2], 0.0);
        assert_eq!(under[3], 0.0);
        // The exponent-bit clamp saturates at the `nearest` tie: `-126.5` rounds to `-126`
        // (a normal power of two) while anything below it rounds to `-127` (zero bits),
        // and `127.5` rounds to `128` (all-ones exponent, `+inf`).
        let edge = Lane4::from_f32s(-126.0, -126.9, 127.0, 127.5)
            .exp2()
            .to_f32s();
        assert!(edge[0].is_finite() && edge[0] > 0.0);
        assert_eq!(edge[1], 0.0);
        assert!(edge[2].is_finite() && edge[2] > 1.0e38);
        assert_eq!(edge[3], f32::INFINITY);
        assert!(Lane4::splat_f32(f32::NAN).exp2().to_f32s()[0].is_nan());
    }

    #[test]
    fn exp2_accuracy_over_normal_range() {
        // Max relative error 1e-5 over [-100, 100], including exact 2^0 = 1.
        for i in 0..=400 {
            let x = -100.0 + 200.0 * i as f32 / 400.0;
            let got = Lane4::splat_f32(x).exp2().to_f32s()[0];
            let want = x.exp2();
            assert!(
                (got - want).abs() <= 1e-5 * want,
                "exp2({x}) = {got:e}, want {want:e}"
            );
        }
    }

    #[test]
    fn sin_cos_log2_pow_sanity() {
        // sin/cos stay within 1e-5 of the exact values at the cardinal angles.
        let (s, c) = Lane4::from_f32s(0.0, FRAC_PI_2, PI, -FRAC_PI_2).sin_cos();
        let (s, c) = (s.to_f32s(), c.to_f32s());
        assert!(s[0].abs() < 1e-6 && (c[0] - 1.0).abs() < 1e-6);
        assert!((s[1] - 1.0).abs() < 1e-6 && c[1].abs() < 1e-6);
        assert!(s[2].abs() < 1e-5 && (c[2] + 1.0).abs() < 1e-5);
        assert!((s[3] + 1.0).abs() < 1e-6 && c[3].abs() < 1e-6);
        // log2 is exact on powers of two and follows IEEE outside the positive finite range.
        let l = Lane4::from_f32s(1.0, 1024.0, 0.0, -4.0).log2().to_f32s();
        assert_eq!(l[0], 0.0);
        assert!((l[1] - 10.0).abs() < 1e-5);
        assert_eq!(l[2], f32::NEG_INFINITY);
        assert!(l[3].is_nan());
        // pow keeps 0^0 = 1, 0^y = 0, x^0 = 1 and exact integer powers.
        let p = Lane4::from_f32s(0.0, 0.0, 3.0, 2.0)
            .pow(Lane4::from_f32s(0.0, 2.0, 0.0, 10.0))
            .to_f32s();
        assert_eq!(p[0], 1.0);
        assert_eq!(p[1], 0.0);
        assert_eq!(p[2], 1.0);
        assert_eq!(p[3], 1024.0);
    }

    #[test]
    fn log2_follows_ieee_on_special_values() {
        let l = Lane4::from_f32s(0.0, -0.0, -1.0, 1.0).log2().to_f32s();
        assert_eq!(l[0], f32::NEG_INFINITY);
        assert_eq!(l[1], f32::NEG_INFINITY);
        assert!(l[2].is_nan());
        assert_eq!(l[3], 0.0);
        let l = Lane4::from_f32s(2.0, f32::INFINITY, f32::NAN, -0.5)
            .log2()
            .to_f32s();
        assert!((l[0] - 1.0).abs() < 1e-6);
        assert_eq!(l[1], f32::INFINITY);
        assert!(l[2].is_nan() && l[3].is_nan());
        // `log` shares the same special cases.
        let g = Lane4::from_f32s(0.0, f32::INFINITY, -1.0, 1.0)
            .log()
            .to_f32s();
        assert_eq!(g[0], f32::NEG_INFINITY);
        assert_eq!(g[1], f32::INFINITY);
        assert!(g[2].is_nan());
        assert_eq!(g[3], 0.0);
        // Denormals still clamp to `MIN_POSITIVE` on both targets.
        let d = Lane4::from_f32s(f32::from_bits(1), 1e-40, f32::MIN_POSITIVE, 1024.0);
        assert_eq!(d.log2().to_f32s(), [-126.0, -126.0, -126.0, 10.0]);
    }

    #[test]
    fn fract_stays_in_unit_interval() {
        let f = Lane4::from_f32s(-1e-9, -1.0e-30, -0.5, -0.0)
            .fract()
            .to_f32s();
        assert_eq!(f[0], f32::from_bits(0x3F7F_FFFF));
        assert!(f[0] < 1.0);
        assert_eq!(f[1], f32::from_bits(0x3F7F_FFFF));
        assert_eq!(f[2], 0.5);
        assert_eq!(f[3].to_bits(), 0);
        let g = Lane4::from_f32s(0.25, 1.75, -2.25, f32::NAN)
            .fract()
            .to_f32s();
        assert_eq!(g[0], 0.25);
        assert_eq!(g[1], 0.75);
        assert_eq!(g[2], 0.75);
        assert!(g[3].is_nan());
    }

    #[test]
    fn to_u8x4_saturates_every_edge_case() {
        assert_eq!(
            Lane4::from_f32s(f32::NAN, -0.0, 0.0, 0.5).to_u8x4(),
            [0, 0, 0, 128]
        );
        assert_eq!(
            Lane4::from_f32s(1.0, 2.0, f32::INFINITY, f32::NEG_INFINITY).to_u8x4(),
            [255, 255, 255, 0]
        );
        assert_eq!(
            Lane4::from_f32s(-1.0, -1e-9, 1e-9, 0.999_999_94).to_u8x4(),
            [0, 0, 0, 255]
        );
        // Huge magnitudes cross `i32` and `i16` saturation in both directions.
        assert_eq!(
            Lane4::from_f32s(1e30, -1e30, f32::MIN, f32::MAX).to_u8x4(),
            [255, 0, 0, 255]
        );
        // The quad pack takes the same path for every channel.
        let px = Lane4::pack_rgba8_quad(
            Lane4::from_f32s(f32::NAN, f32::INFINITY, -0.0, 0.5),
            Lane4::from_f32s(f32::NEG_INFINITY, 2.0, 1.0, -1.0),
            Lane4::from_f32s(0.0, 0.25, 0.75, 1e30),
            Lane4::from_f32s(-1e30, f32::NAN, -0.0, 1.0),
        );
        assert_eq!(
            px,
            [
                [0, 0, 0, 0],
                [255, 255, 64, 0],
                [0, 255, 191, 0],
                [128, 0, 255, 255]
            ]
        );
    }

    #[test]
    fn fwidth_matches_abs_derivative_sum() {
        let q = Lane4::from_f32s(-1.0, 2.5, 0.0, -0.0);
        let want = [4.5, 6.0, 1.0, 2.5];
        assert_eq!(q.fwidth().to_f32s(), want);
        let e = Lane4::from_f32s(f32::INFINITY, 0.0, 1.0, f32::NAN)
            .fwidth()
            .to_f32s();
        assert_eq!(e[0], f32::INFINITY);
        assert!(e[1].is_nan() && e[2].is_nan() && e[3].is_nan());
        // Bit-for-bit agreement with the two-derivative form on random inputs.
        let mut seed = 0x9e37_79b9u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f32::from_bits(seed)
        };
        for _ in 0..1000 {
            let x = Lane4::from_f32s(next(), next(), next(), next());
            let old = x.dfdx().abs().add(x.dfdy().abs()).to_f32s();
            let new = x.fwidth().to_f32s();
            for i in 0..4 {
                assert!(
                    new[i].to_bits() == old[i].to_bits() || (new[i].is_nan() && old[i].is_nan()),
                    "lane {i}: {} vs {}",
                    new[i],
                    old[i]
                );
            }
        }
    }

    #[test]
    fn asin_acos_are_accurate_near_unit() {
        let e = f32::from_bits(0x3F7F_FFFF); // largest f32 below 1.0
        let a = Lane4::from_f32s(1.0, -1.0, e, -e).asin().to_f32s();
        assert_eq!(a[0], FRAC_PI_2);
        assert_eq!(a[1], -FRAC_PI_2);
        for (got, x) in [(a[2], e), (a[3], -e)] {
            let want = x.asin();
            assert!((got - want).abs() < 1e-4, "asin({x}) = {got}, want {want}");
        }
        let c = Lane4::from_f32s(1.0, -1.0, e, -e).acos().to_f32s();
        assert_eq!(c[0], 0.0);
        assert_eq!(c[1], PI);
        for (got, x) in [(c[2], e), (c[3], -e)] {
            let want = x.acos();
            assert!((got - want).abs() < 1e-4, "acos({x}) = {got}, want {want}");
        }
        // Out-of-range input clamps; NaN stays NaN and zero stays zero.
        let o = Lane4::from_f32s(2.0, -2.0, f32::NAN, 0.0).asin().to_f32s();
        assert_eq!(o[0], FRAC_PI_2);
        assert_eq!(o[1], -FRAC_PI_2);
        assert!(o[2].is_nan());
        assert_eq!(o[3].to_bits(), 0);
        // Sweep the last decades towards `+-1`, where `1 - x * x` would cancel.
        for shift in [8u32, 12, 16, 20, 24] {
            let x = 1.0 - 2f32.powi(-(shift as i32));
            for s in [x, -x] {
                let (got, want) = (Lane4::splat_f32(s).asin().to_f32s()[0], s.asin());
                assert!((got - want).abs() < 1e-4, "asin({s}) = {got}, want {want}");
                let (got, want) = (Lane4::splat_f32(s).acos().to_f32s()[0], s.acos());
                assert!((got - want).abs() < 1e-4, "acos({s}) = {got}, want {want}");
            }
        }
    }

    #[test]
    fn atan2_handles_signed_zeros_like_ieee() {
        let y = Lane4::from_f32s(0.0, -0.0, 0.0, -0.0);
        let x = Lane4::from_f32s(0.0, 0.0, -0.0, -0.0);
        assert_eq!(
            y.atan2(x).to_bits(),
            [0, (-0.0f32).to_bits(), PI.to_bits(), (-PI).to_bits()]
        );
        // A `-0.0` x is the negative axis for non-zero y and keeps the sign of `y`.
        let y = Lane4::from_f32s(1.0, -1.0, 0.0, -0.0);
        let r = y.atan2(Lane4::splat_f32(-0.0)).to_f32s();
        assert!((r[0] - FRAC_PI_2).abs() < 1e-6);
        assert!((r[1] + FRAC_PI_2).abs() < 1e-6);
        assert_eq!(r[2], PI);
        assert_eq!(r[3], -PI);
        // Signed zeros on the positive axis keep their sign, quadrants stay symmetric.
        let y = Lane4::from_f32s(0.0, -0.0, 1.0, -1.0);
        let x = Lane4::from_f32s(1.0, 1.0, -1.0, -1.0);
        let r = y.atan2(x).to_f32s();
        assert_eq!(r[0].to_bits(), 0);
        assert_eq!(r[1].to_bits(), (-0.0f32).to_bits());
        assert!((r[2] - 3.0 * PI / 4.0).abs() < 1e-4);
        assert!((r[3] + 3.0 * PI / 4.0).abs() < 1e-4);
    }

    /// `mask_any`/`mask_all` are the `vpmovmskb` fast path over bit 7 of each byte, so they are
    /// defined for canonical all-0/all-1 lane masks. `any_true`/`all_true` keep the wider meaning.
    #[test]
    fn mask_any_and_mask_all_read_canonical_lane_masks() {
        let all = Lane4::all_ones();
        let none = Lane4::zero();
        assert!(all.mask_any() && all.mask_all());
        assert!(!none.mask_any() && !none.mask_all());
        for lane in 0..4 {
            let mut bits = [0u32; 4];
            bits[lane] = u32::MAX;
            let one = Lane4::from_bits(bits);
            assert!(one.mask_any(), "lane {lane}");
            assert!(!one.mask_all(), "lane {lane}");
            assert!(one.any_true() && !one.all_true(), "lane {lane}");
        }
        // Negative control: bit 31 clear is non-zero for `any_true`/`all_true` but invisible to
        // the bit-7 mask. The scalar port delegates to `any_true`/`all_true`, so only the wasm
        // path rejects it; both functions are defined for canonical masks only.
        let partial = Lane4::from_bits([0x007f_7f7f; 4]);
        let bit7 = cfg!(all(target_arch = "wasm32", target_feature = "simd128"));
        assert!(partial.any_true() && partial.all_true());
        assert_eq!(partial.mask_any(), !bit7);
        assert_eq!(partial.mask_all(), !bit7);
        assert!(Lane4::from_bits([0xffff_80ff; 4]).mask_all());
    }

    #[test]
    fn quad_mask_covers_all_sixteen_quad_patterns() {
        for bits in 0u8..16 {
            let mut quads = [Lane4::zero(); 4];
            for (q, quad) in quads.iter_mut().enumerate() {
                if bits & (1 << q) != 0 {
                    *quad = Lane4::all_ones();
                }
            }
            let lanes = Lane16(quads);
            assert_eq!(lanes.quad_mask(), bits, "pattern {bits:04b}");
            assert_eq!(lanes.mask_any(), bits != 0, "pattern {bits:04b}");
            assert_eq!(lanes.mask_all(), bits == 15, "pattern {bits:04b}");
            assert_eq!(lanes.any_true(), bits != 0, "pattern {bits:04b}");
            assert_eq!(lanes.all_true(), bits == 15, "pattern {bits:04b}");
        }
        // A half-active quad is live for `quad_mask`/`mask_any` but blocks `mask_all`.
        let mut quads = [Lane4::all_ones(); 4];
        quads[2] = Lane4::from_bits([u32::MAX, 0, u32::MAX, u32::MAX]);
        let lanes = Lane16(quads);
        assert_eq!(lanes.quad_mask(), 0xf);
        assert!(lanes.mask_any() && !lanes.mask_all());
        // Negative control: bit 30 keeps `any_true`/`all_true` true. The scalar port delegates
        // to them, so only the wasm bit-7 path reports that quad as inactive.
        quads[2] = Lane4::from_bits([1 << 30; 4]);
        let lanes = Lane16(quads);
        let bit7 = cfg!(all(target_arch = "wasm32", target_feature = "simd128"));
        assert_eq!(lanes.quad_mask(), if bit7 { 0b1011 } else { 0b1111 });
        assert!(lanes.any_true() && lanes.all_true());
    }

    #[test]
    fn mask_zero_keeps_only_the_selected_lanes() {
        let v = Lane4::from_f32s(1.0, -2.0, 3.5, -4.25);
        let m = Lane4::mask_from_bools([true, false, true, false]);
        assert_eq!(v.mask_zero(m).to_f32s(), [1.0, 0.0, 3.5, 0.0]);
        assert_eq!(v.mask_zero(m.not()).to_f32s(), [0.0, -2.0, 0.0, -4.25]);
        assert_eq!(v.mask_zero(Lane4::zero()).to_bits(), [0; 4]);
        assert_eq!(v.mask_zero(Lane4::all_ones()).to_bits(), v.to_bits());
        // The complement keeps exactly the lanes the mask drops, so the halves reassemble into
        // `v` under a bitwise `or` (this is how `select` stays exact without `bitselect`).
        assert_eq!(
            v.mask_zero(m).or(v.mask_zero(m.not())).to_bits(),
            v.to_bits()
        );
        let lanes = Lane16::from_array(core::array::from_fn(|i| i as f32));
        let mut quads = [Lane4::all_ones(); 4];
        quads[1] = Lane4::zero();
        let want: [f32; 16] = [
            0.0, 1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0,
        ];
        assert_eq!(lanes.mask_zero(Lane16(quads)).to_array(), want);
    }

    #[test]
    fn select_moves_canonical_lane_masks_bitwise() {
        let t = Lane4::from_f32s(1.0, 2.0, 3.0, 4.0);
        let f = Lane4::from_f32s(-1.0, -2.0, -3.0, -4.0);
        for bits in 0u8..16 {
            let m = Lane4::mask_from_bools([
                bits & 1 != 0,
                bits & 2 != 0,
                bits & 4 != 0,
                bits & 8 != 0,
            ]);
            let want: [f32; 4] = core::array::from_fn(|i| {
                if bits & (1 << i) != 0 {
                    i as f32 + 1.0
                } else {
                    -(i as f32 + 1.0)
                }
            });
            assert_eq!(Lane4::select(m, t, f).to_f32s(), want, "pattern {bits:04b}");
            // `relaxed_laneselect` equals `v128.bitselect` on canonical masks, so the two
            // `mask_zero` halves must reassemble into the same bits.
            assert_eq!(
                Lane4::select(m, t, f).to_bits(),
                t.mask_zero(m).or(f.mask_zero(m.not())).to_bits(),
                "pattern {bits:04b}"
            );
        }
        assert_eq!(Lane4::select(Lane4::zero(), t, f).to_bits(), f.to_bits());
        assert_eq!(
            Lane4::select(Lane4::all_ones(), t, f).to_bits(),
            t.to_bits()
        );
    }

    /// Angles past `TRIG_FAST_LIMIT` take the exact scalar path: `|sin| <= 1`, no collapse past
    /// `1e5`, and NaN/inf stay NaN (audit P1: `|sin(5.3e7)| > 1.0`, `sin(1e9) = 8.9e9`).
    #[test]
    fn trig_handles_huge_and_non_finite_angles() {
        for x in [0.0f32, 1e5, 6.450_883e5, 5.283_918e7, 1e8, 1e9, -1e8] {
            let (want_sin, want_cos) = (x.sin(), x.cos());
            let one = Lane4::splat_f32(x);
            let (s, c) = one.sin_cos();
            let (s, c) = (s.to_f32s()[0], c.to_f32s()[0]);
            assert!(
                (s - want_sin).abs() <= 2e-6,
                "sin({x}) = {s}, want {want_sin}"
            );
            assert!(
                (c - want_cos).abs() <= 2e-6,
                "cos({x}) = {c}, want {want_cos}"
            );
            assert!(
                s.abs() <= 1.0 && c.abs() <= 1.0,
                "sin({x}) = {s}, cos({x}) = {c}"
            );
            assert!(
                (one.sin().to_f32s()[0] - want_sin).abs() <= 2e-6,
                "sin({x})"
            );
            assert!(
                (one.cos().to_f32s()[0] - want_cos).abs() <= 2e-6,
                "cos({x})"
            );
        }
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let one = Lane4::splat_f32(x);
            let (s, c) = one.sin_cos();
            assert!(s.to_f32s()[0].is_nan(), "sin_cos sin({x})");
            assert!(c.to_f32s()[0].is_nan(), "sin_cos cos({x})");
            assert!(one.sin().to_f32s()[0].is_nan(), "sin({x})");
            assert!(one.cos().to_f32s()[0].is_nan(), "cos({x})");
        }
    }

    /// Every normal shader angle stays on the polynomial fast path, within 2e-6 of `f32::sin` and
    /// `f32::cos`; the single-output and paired forms agree on the same lane.
    #[test]
    fn trig_fast_path_matches_libm_inside_the_limit() {
        for i in -400..=400 {
            let x = i as f32 * (TRIG_FAST_LIMIT / 400.0);
            let one = Lane4::splat_f32(x);
            let s = one.sin().to_f32s()[0];
            let c = one.cos().to_f32s()[0];
            assert!((s - x.sin()).abs() <= 2e-6, "sin({x}) = {s}");
            assert!((c - x.cos()).abs() <= 2e-6, "cos({x}) = {c}");
            assert!(s.abs() <= 1.0 && c.abs() <= 1.0, "x = {x}");
            let (ps, pc) = one.sin_cos();
            assert!((ps.to_f32s()[0] - s).abs() <= 2e-6, "sin_cos({x}) sin");
            assert!((pc.to_f32s()[0] - c).abs() <= 2e-6, "sin_cos({x}) cos");
        }
        let edge = TRIG_FAST_LIMIT + 1.0;
        let s = Lane4::splat_f32(edge).sin().to_f32s()[0];
        assert!((s - edge.sin()).abs() <= 2e-6, "sin({edge}) = {s}");
    }

    #[test]
    fn integer_lanes_extract_and_splat_bits_exactly() {
        let patterns = [0x7fff_ffffu32, 0x8000_0000, 0xffff_ffff, 0x7f80_0001];
        let v = Lane4::from_bits(patterns);
        assert_eq!(v.to_u32s(), patterns);
        assert_eq!(v.to_i32s(), patterns.map(|b| b as i32));
        assert_eq!(v.to_bits(), patterns);
        for bits in patterns {
            assert_eq!(Lane4::splat_bits(bits).to_bits(), [bits; 4]);
            assert_eq!(Lane4::splat_u32(bits).to_bits(), [bits; 4]);
            assert_eq!(Lane4::splat_i32(bits as i32).to_bits(), [bits; 4]);
        }
        let lanes: [u32; 16] = core::array::from_fn(|i| patterns[i & 3]);
        let l16 = Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(core::array::from_fn(|l| lanes[q * 4 + l]))
        }));
        assert_eq!(l16.to_u32_array(), lanes);
        assert_eq!(l16.to_i32_array(), lanes.map(|b| b as i32));
        assert_eq!(
            Lane16::splat_u32(0x8000_0000).to_u32_array(),
            [0x8000_0000; 16]
        );
        assert_eq!(Lane16::splat_i32(-1).to_i32_array(), [-1; 16]);
    }

    #[test]
    fn integer_lane_binary_ops_match_scalar_wrapping() {
        let a = Lane4::from_bits([i32::MAX as u32, i32::MIN as u32, 0x1000_0000, 7]);
        let b = Lane4::from_bits([1, 1, 0x10, 3]);
        assert_eq!(
            a.i32_add(b).to_i32s(),
            [i32::MIN, i32::MIN + 1, 0x1000_0010, 10]
        );
        assert_eq!(
            a.i32_sub(b).to_i32s(),
            [i32::MAX - 1, i32::MAX, 0x0fff_fff0, 4]
        );
        let m = Lane4::from_bits([0x0001_0000, 0xffff_ffff, 0x7fff_ffff, 0]);
        let n = Lane4::from_bits([0x0001_0000, 2, 2, 5]);
        assert_eq!(m.i32_mul(n).to_u32s(), [0, 0xffff_fffe, 0xffff_fffe, 0]);

        let a = Lane4::from_bits([(-5i32) as u32, 5, i32::MIN as u32, i32::MAX as u32]);
        let b = Lane4::from_bits([0, 5, 0, (-1i32) as u32]);
        assert_eq!(a.i32_min(b).to_i32s(), [-5, 5, i32::MIN, -1]);
        assert_eq!(a.i32_max(b).to_i32s(), [0, 5, 0, i32::MAX]);
        let ua = Lane4::from_bits([0x8000_0000, 0, 0xffff_ffff, 7]);
        let ub = Lane4::from_bits([0x7fff_ffff, 1, 0, 7]);
        assert_eq!(ua.u32_min(ub).to_u32s(), [0x7fff_ffff, 0, 0, 7]);
        assert_eq!(ua.u32_max(ub).to_u32s(), [0x8000_0000, 1, 0xffff_ffff, 7]);

        let x = Lane4::from_bits([(-1i32) as u32, 1, i32::MIN as u32, i32::MAX as u32]);
        let y = Lane4::from_bits([0, 1, 0, (-1i32) as u32]);
        let mask = |m: Lane4| -> [bool; 4] { m.to_u32s().map(|w| w == u32::MAX) };
        assert_eq!(mask(x.i32_eq(y)), [false, true, false, false]);
        assert_eq!(mask(x.i32_ne(y)), [true, false, true, true]);
        assert_eq!(mask(x.i32_lt(y)), [true, false, true, false]);
        assert_eq!(mask(x.i32_le(y)), [true, true, true, false]);
        assert_eq!(mask(x.i32_gt(y)), [false, false, false, true]);
        assert_eq!(mask(x.i32_ge(y)), [false, true, false, true]);
        assert_eq!(mask(x.u32_lt(y)), [false, false, false, true]);
        assert_eq!(mask(x.u32_le(y)), [false, true, false, true]);
        assert_eq!(mask(x.u32_gt(y)), [true, false, true, false]);
        assert_eq!(mask(x.u32_ge(y)), [true, true, true, false]);

        let a = Lane4::from_bits([0x0f0f_0f0f, 0x8000_0000, 0xffff_ffff, 0x1234_5678]);
        let b = Lane4::from_bits([0x00ff_00ff, 0x8000_0001, 0, 0x0000_ffff]);
        assert_eq!(
            a.bit_and_raw(b).to_u32s(),
            [0x000f_000f, 0x8000_0000, 0, 0x5678]
        );
        assert_eq!(
            a.bit_or_raw(b).to_u32s(),
            [0x0fff_0fff, 0x8000_0001, 0xffff_ffff, 0x1234_ffff]
        );
        assert_eq!(
            a.bit_xor_raw(b).to_u32s(),
            [0x0ff0_0ff0, 1, 0xffff_ffff, 0x1234_a987]
        );

        let v = Lane4::from_bits([1, (-8i32) as u32, 0x8000_0000, (-1i32) as u32]);
        let s = Lane4::from_bits([0, 1, 1, 33]);
        assert_eq!(
            v.i32_shl_raw(s).to_bits(),
            [1, (-16i32) as u32, 0, (-2i32) as u32]
        );
        assert_eq!(
            v.i32_shr_raw(s).to_bits(),
            [1, (-4i32) as u32, 0xc000_0000, (-1i32) as u32]
        );
        let us = Lane4::from_bits([0, 1, 1, 31]);
        assert_eq!(
            v.u32_shr_raw(us).to_u32s(),
            [1, 0x7fff_fffc, 0x4000_0000, 1]
        );

        let num = Lane4::from_bits([(-7i32) as u32, 7, i32::MIN as u32, 5]);
        let den = Lane4::from_bits([2, 0, (-1i32) as u32, 0]);
        assert_eq!(num.i32_div(den).to_i32s(), [-3, 0, i32::MIN, 0]);
        assert_eq!(num.i32_rem(den).to_i32s(), [-1, 0, 0, 0]);
        let u_num = Lane4::from_bits([0xffff_ffff, 7, 5, 1]);
        let u_den = Lane4::from_bits([2, 0, 0, 3]);
        assert_eq!(u_num.u32_div(u_den).to_u32s(), [0x7fff_ffff, 0, 0, 0]);
        assert_eq!(u_num.u32_rem(u_den).to_u32s(), [1, 0, 0, 1]);
    }

    #[test]
    fn integer_lane_unary_ops_and_conversions_match_scalar() {
        let v = Lane4::from_bits([i32::MIN as u32, (-5i32) as u32, 0, 5]);
        assert_eq!(v.i32_neg().to_i32s(), [i32::MIN, 5, 0, -5]);
        assert_eq!(v.i32_abs().to_i32s(), [i32::MIN, 5, 0, 5]);
        assert_eq!(v.i32_sign().to_i32s(), [-1, -1, 0, 1]);
        assert_eq!(
            v.bit_not_raw().to_u32s(),
            [i32::MAX as u32, 4, u32::MAX, !5u32]
        );

        let f = Lane4::from_bits([0, (-1i32) as u32, i32::MAX as u32, i32::MIN as u32]);
        let want_i: [u32; 4] = [0i32, -1, i32::MAX, i32::MIN].map(|x| (x as f32).to_bits());
        assert_eq!(f.i32_to_f32().to_bits(), want_i);
        let u = Lane4::from_bits([0, 1, 0x8000_0000, 0xffff_ffff]);
        let want_u: [u32; 4] = [0u32, 1, 0x8000_0000, 0xffff_ffff].map(|x| (x as f32).to_bits());
        assert_eq!(u.u32_to_f32().to_bits(), want_u);

        let f = Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.9);
        assert_eq!(f.f32_to_i32().to_i32s(), [0, i32::MAX, i32::MIN, -1]);
        let g = Lane4::from_f32s(1.9, -0.0, 1e30, -1e30);
        assert_eq!(g.f32_to_i32().to_i32s(), [1, 0, i32::MAX, i32::MIN]);
        let h = Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.5);
        assert_eq!(h.f32_to_u32().to_u32s(), [0, u32::MAX, 0, 0]);
        let k = Lane4::from_f32s(1.9, 2.5, 1e30, 0.0);
        assert_eq!(k.f32_to_u32().to_u32s(), [1, 2, u32::MAX, 0]);

        let m = Lane4::from_bits([0, 1, 0x8000_0000, 0xffff_ffff]);
        assert_eq!(m.i32_to_bool().to_u32s(), [0, u32::MAX, u32::MAX, u32::MAX]);
        assert_eq!(m.bool_to_i32().to_u32s(), [0, 1, 1, 1]);

        let a16 = Lane16::splat_i32(1);
        let b16 = Lane16::splat_i32(2);
        assert_eq!(a16.i32_add(b16).to_i32_array(), [3; 16]);
        assert_eq!(a16.i32_lt(b16).to_u32_array(), [u32::MAX; 16]);
        assert_eq!(b16.i32_sub(a16).to_i32_array(), [1; 16]);
        assert_eq!(a16.i32_to_bool().to_u32_array(), [u32::MAX; 16]);
        assert_eq!(Lane16::splat_u32(0).bool_to_i32().to_u32_array(), [0; 16]);
        assert_eq!(a16.i32_neg().to_i32_array(), [-1; 16]);
        assert_eq!(a16.i32_mul(b16).to_i32_array(), [2; 16]);
        assert_eq!(a16.bit_not_raw().to_i32_array(), [!1; 16]);
        assert_eq!(Lane16::splat_f32(2.0).f32_to_i32().to_i32_array(), [2; 16]);
        assert_eq!(Lane16::splat_i32(-3).i32_abs().to_i32_array(), [3; 16]);
    }
}
