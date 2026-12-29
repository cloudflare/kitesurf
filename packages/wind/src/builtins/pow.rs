// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Copyright (c) 2018-2026, Arm Limited.
// SPDX-License-Identifier: MIT OR Apache-2.0 WITH LLVM-exception

//! Double-precision `x ** y` ported from Arm optimized-routines without FMA,
//! matching glibc/Chrome precision on Wasm while keeping ECMA-262 special cases.

use super::pow_data::{
    EXP_N, EXP_POLY, EXP_TAB, EXP_TABLE_BITS, INV_LN2_N, LN2_HI, LN2_LO, LOG_POLY, LOG_TAB,
    NEG_LN2_HI_N, NEG_LN2_LO_N, POW_LOG_N, POW_LOG_TABLE_BITS, SHIFT,
};

const OFF: u64 = 0x3fe6_9555_0000_0000;
const SIGN_MASK: u64 = 1u64 << 63;
const ABS_MASK: u64 = !SIGN_MASK;
const ONE_BITS: u64 = 0x3ff0_0000_0000_0000;
const INF_BITS: u64 = 0x7ff0_0000_0000_0000;
const SIGN_BIAS: u32 = 0x800 << EXP_TABLE_BITS;
const TOP12_2M54: u32 = 0x3c9;
const TOP12_512: u32 = 0x408;
const TOP12_1024: u32 = 0x409;
const P52: f64 = f64::from_bits(0x4330_0000_0000_0000);
const P1009: f64 = f64::from_bits(0x7f00_0000_0000_0000);
const P_M1022: f64 = f64::from_bits(0x0010_0000_0000_0000);

#[inline]
fn top12(x: f64) -> u32 {
    (x.to_bits() >> 52) as u32
}

#[inline]
fn zeroinfnan(bits: u64) -> bool {
    bits.wrapping_mul(2).wrapping_sub(1) >= (INF_BITS * 2) - 1
}

// Returns 0 if not an integer, 1 if an odd integer, or 2 if an even integer.
// Relies on `iy` representing a non-zero finite value; bit 52 aliases the 2^0 bit at e == 0x3ff.
#[inline]
fn checkint(iy: u64) -> u32 {
    let e = ((iy >> 52) & 0x7ff) as u32;
    if e < 0x3ff {
        return 0;
    }
    if e > 0x3ff + 52 {
        return 2;
    }
    let shift = 0x3ff + 52 - e;
    if (iy & ((1u64 << shift) - 1)) != 0 {
        return 0;
    }
    if (iy & (1u64 << shift)) != 0 { 1 } else { 2 }
}

// Computes `(y, tail)` such that `y + tail ~= ln(x)` with about 68 bits of precision.
// `ix` holds normalized bits whose exponent may wrap into the sign bit for subnormal inputs.
#[inline]
fn log_inline(ix: u64) -> (f64, f64) {
    let tmp = ix.wrapping_sub(OFF);
    let i = ((tmp >> (52 - POW_LOG_TABLE_BITS)) as usize) & (POW_LOG_N - 1);
    let k = (tmp as i64) >> 52;
    let iz = ix.wrapping_sub(tmp & (0xfffu64 << 52));
    let z = f64::from_bits(iz);
    let kd = k as f64;

    let (invc_bits, logc_bits, logctail_bits) = LOG_TAB[i];
    let invc = f64::from_bits(invc_bits);
    let logc = f64::from_bits(logc_bits);
    let logctail = f64::from_bits(logctail_bits);

    // Split `z` so `rhi`, `rlo`, and `rhi * rhi` are exact without FMA.
    // This keeps relative log error below 1.5 * 2^-68 on targets without hardware FMA.
    let zhi = f64::from_bits(iz.wrapping_add(1u64 << 31) & (!0u64 << 32));
    let zlo = z - zhi;
    let rhi = zhi * invc - 1.0;
    let rlo = zlo * invc;
    let r = rhi + rlo;

    let t1 = kd * f64::from_bits(LN2_HI) + logc;
    let t2 = t1 + r;
    let lo1 = kd * f64::from_bits(LN2_LO) + logctail;
    let lo2 = t1 - t2 + r;

    let a0 = f64::from_bits(LOG_POLY[0]);
    let ar = a0 * r;
    let ar2 = r * ar;
    let ar3 = r * ar2;
    let arhi = a0 * rhi;
    let arhi2 = rhi * arhi;
    let hi = t2 + arhi2;
    let lo3 = rlo * (ar + arhi);
    let lo4 = t2 - hi + arhi2;

    let p = ar3
        * (f64::from_bits(LOG_POLY[1])
            + r * f64::from_bits(LOG_POLY[2])
            + ar2
                * (f64::from_bits(LOG_POLY[3])
                    + r * f64::from_bits(LOG_POLY[4])
                    + ar2 * (f64::from_bits(LOG_POLY[5]) + r * f64::from_bits(LOG_POLY[6]))));
    let lo = lo1 + lo2 + lo3 + lo4 + p;
    let y = hi + lo;
    let tail = hi - y + lo;
    (y, tail)
}

// Handles `exp_inline` results near overflow or in the subnormal range where `sbits`
// overflowed its 11-bit exponent field and subnormals need single-rounding compensation.
#[cold]
#[inline(never)]
fn exp_special(tmp: f64, sbits: u64, ki: u64) -> f64 {
    if (ki & 0x8000_0000) == 0 {
        let scale = f64::from_bits(sbits.wrapping_sub(1009u64 << 52));
        return P1009 * (scale + scale * tmp);
    }
    let sbits = sbits.wrapping_add(1022u64 << 52);
    let scale = f64::from_bits(sbits);
    let mut y = scale + scale * tmp;
    if y.abs() < 1.0 {
        let one = if y < 0.0 { -1.0 } else { 1.0 };
        let lo = scale - y + scale * tmp;
        let hi = one + y;
        let lo = one - hi + y + lo;
        y = (hi + lo) - one;
        if y == 0.0 {
            y = f64::from_bits(sbits & SIGN_MASK);
        }
    }
    P_M1022 * y
}

#[inline]
fn exp_inline(x: f64, xtail: f64, sign_bias: u32) -> f64 {
    let mut abstop = top12(x) & 0x7ff;
    if abstop.wrapping_sub(TOP12_2M54) >= TOP12_512 - TOP12_2M54 {
        if abstop < TOP12_2M54 {
            return if sign_bias != 0 { -1.0 } else { 1.0 };
        }
        if abstop >= TOP12_1024 {
            let neg_result = sign_bias != 0;
            if (x.to_bits() >> 63) != 0 {
                return if neg_result { -0.0 } else { 0.0 };
            }
            return if neg_result {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        abstop = 0;
    }

    let z = f64::from_bits(INV_LN2_N) * x;
    let shift = f64::from_bits(SHIFT);
    let kd = z + shift;
    let ki = kd.to_bits();
    let kd = kd - shift;

    let mut r = x + kd * f64::from_bits(NEG_LN2_HI_N) + kd * f64::from_bits(NEG_LN2_LO_N);
    r += xtail;

    let (tail_bits, h_bits) = EXP_TAB[(ki as usize) & (EXP_N - 1)];
    let top = ki.wrapping_add(u64::from(sign_bias)) << (52 - EXP_TABLE_BITS);
    let tail = f64::from_bits(tail_bits);
    let sbits = h_bits.wrapping_add(top);

    let r2 = r * r;
    let tmp = tail
        + r
        + r2 * (f64::from_bits(EXP_POLY[0]) + r * f64::from_bits(EXP_POLY[1]))
        + r2 * r2 * (f64::from_bits(EXP_POLY[2]) + r * f64::from_bits(EXP_POLY[3]));
    if abstop == 0 {
        return exp_special(tmp, sbits, ki);
    }
    let scale = f64::from_bits(sbits);
    scale + scale * tmp
}

// Evaluates `sign * exp(y * log(x))` with an exact 26x26-bit split product instead of FMA
// so the residual `elo` stays within `|ehi| * 2^-25` on Wasm.
#[inline]
fn pow_core(ix: u64, y: f64, iy: u64, sign_bias: u32) -> f64 {
    let (hi, lo) = log_inline(ix);
    let yhi = f64::from_bits(iy & (!0u64 << 27));
    let ylo = y - yhi;
    let lhi = f64::from_bits(hi.to_bits() & (!0u64 << 27));
    let llo = hi - lhi + lo;
    let ehi = yhi * lhi;
    let elo = ylo * lhi + y * llo;
    exp_inline(ehi, elo, sign_bias)
}

// ECMA-262 differs from C `pow` when `y` is NaN or infinite: `1 ** NaN` and `(+-1) ** +-Inf`
// are NaN rather than 1, while `NaN ** +-0` is 1.
fn pow_zeroinfnan_y(x: f64, y: f64, ix: u64, iy: u64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if (iy << 1) == 0 {
        return 1.0;
    }
    if x.is_nan() {
        return f64::NAN;
    }
    let mag_bits = ix & ABS_MASK;
    if mag_bits == ONE_BITS {
        return f64::NAN;
    }
    let large = (mag_bits > ONE_BITS) == ((iy >> 63) == 0);
    if large { f64::INFINITY } else { 0.0 }
}

#[cold]
#[inline(never)]
fn pow_special(x: f64, y: f64) -> f64 {
    let mut ix = x.to_bits();
    let iy = y.to_bits();
    let mut topx = (ix >> 52) as u32;
    let topy = (iy >> 52) as u32;
    if zeroinfnan(iy) {
        return pow_zeroinfnan_y(x, y, ix, iy);
    }
    if zeroinfnan(ix) {
        if x.is_nan() {
            return f64::NAN;
        }
        let negative = (ix >> 63) != 0 && checkint(iy) == 1;
        let infinite_result = x.is_infinite() == ((iy >> 63) == 0);
        let value = if infinite_result { f64::INFINITY } else { 0.0 };
        return if negative { -value } else { value };
    }
    let mut sign_bias = 0u32;
    if (ix >> 63) != 0 {
        let yint = checkint(iy);
        if yint == 0 {
            return f64::NAN;
        }
        if yint == 1 {
            sign_bias = SIGN_BIAS;
        }
        ix &= ABS_MASK;
        topx &= 0x7ff;
    }
    let abstop_y = topy & 0x7ff;
    if abstop_y.wrapping_sub(0x3be) >= 0x43e - 0x3be {
        if ix == ONE_BITS || abstop_y < 0x3be {
            return 1.0;
        }
        let overflow = (ix > ONE_BITS) == (topy < 0x800);
        return if overflow { f64::INFINITY } else { 0.0 };
    }
    if topx == 0 {
        ix = (f64::from_bits(ix) * P52).to_bits();
        ix = ix.wrapping_sub(52u64 << 52);
    }
    pow_core(ix, y, iy, sign_bias)
}

#[cfg(feature = "local-math-cold")]
pub(crate) fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    exp_inline(x, 0.0, 0)
}

pub(crate) fn pow(x: f64, y: f64) -> f64 {
    // The two most common exponents have an exact operation of their own, which rounds
    // once and so returns what the general way does. sqrt would keep the sign of -0.
    if y == 2.0 {
        return x * x;
    }
    if y == 0.5 && x > 0.0 {
        return crate::platform::math::sqrt(x);
    }
    let ix = x.to_bits();
    let iy = y.to_bits();
    let topx = (ix >> 52) as u32;
    let topy = (iy >> 52) as u32;
    if topx.wrapping_sub(0x001) >= 0x7ff - 0x001
        || (topy & 0x7ff).wrapping_sub(0x3be) >= 0x43e - 0x3be
    {
        return pow_special(x, y);
    }
    pow_core(ix, y, iy, 0)
}

#[cfg(test)]
mod tests {
    use super::pow;

    #[test]
    #[cfg(feature = "local-math-cold")]
    fn exp_is_exact_at_one_and_keeps_the_special_values() {
        use super::exp;
        assert_eq!(exp(1.0), core::f64::consts::E);
        assert_eq!(exp(-1.0), 1.0 / core::f64::consts::E);
        assert_eq!((exp(0.0), exp(-0.0)), (1.0, 1.0));
        assert_eq!(exp(f64::INFINITY), f64::INFINITY);
        assert_eq!(exp(f64::NEG_INFINITY).to_bits(), 0);
        assert!(exp(f64::NAN).is_nan());
        assert_eq!((exp(710.0), exp(-746.0)), (f64::INFINITY, 0.0));
        assert_eq!(exp(-745.0), f64::from_bits(1));
    }

    #[test]
    fn chrome_bit_patterns() {
        let cases: [(u64, u64, u64); 44] = [
            // Exact and everyday pairs, including 99**9 and 81**-4 where FreeBSD powf drifts.
            // Expected bit patterns come directly from Chrome's `base ** exponent`.
            (
                0x4058_c000_0000_0000,
                0x4022_0000_0000_0000,
                0x43a9_5aee_3170_e8f9,
            ),
            (
                0x4054_4000_0000_0000,
                0xc010_0000_0000_0000,
                0x3e58_f192_41e2_8c7d,
            ),
            (
                0x4024_0000_0000_0000,
                0x402e_0000_0000_0000,
                0x430c_6bf5_2634_0000,
            ),
            (
                0x4024_0000_0000_0000,
                0xc014_0000_0000_0000,
                0x3ee4_f8b5_88e3_68f1,
            ),
            (
                0x4024_0000_0000_0000,
                0x4073_4000_0000_0000,
                0x7fe1_ccf3_85eb_c8a0,
            ),
            (
                0x4014_0000_0000_0000,
                0x4039_0000_0000_0000,
                0x4390_8b2a_2c28_0291,
            ),
            (
                0x4058_c000_0000_0000,
                0x4058_c000_0000_0000,
                0x68f3_c8db_0093_7255,
            ),
            (
                0x3ff1_9999_9999_999a,
                0x4024_0000_0000_0000,
                0x4004_bffc_0c03_023e,
            ),
            (
                0x3fb9_9999_9999_999a,
                0x4008_0000_0000_0000,
                0x3f50_624d_d2f1_a9fd,
            ),
            (
                0x4000_0000_0000_0000,
                0x3fe0_0000_0000_0000,
                0x3ff6_a09e_667f_3bcd,
            ),
            (
                0x4022_0000_0000_0000,
                0x3fe0_0000_0000_0000,
                0x4008_0000_0000_0000,
            ),
            (
                0x4008_0000_0000_0000,
                0xbfe0_0000_0000_0000,
                0x3fe2_79a7_4590_331c,
            ),
            // Near overflow and overflow boundary (`2**1023.9999999999999`, `10**308.25...`,
            // `MAX_VALUE**1`, and signed infinities from odd/even negative-base overflow).
            (
                0x4000_0000_0000_0000,
                0x408f_f800_0000_0000,
                0x7fe0_0000_0000_0000,
            ),
            (
                0x4000_0000_0000_0000,
                0x408f_ffff_ffff_ffff,
                0x7fef_ffff_ffff_fd3a,
            ),
            (
                0x4024_0000_0000_0000,
                0x4073_4413_509f_79fe,
                0x7fef_ffff_ffff_fba1,
            ),
            (
                0x4024_0000_0000_0000,
                0x4073_4413_509f_7a00,
                0x7ff0_0000_0000_0000,
            ),
            (
                0x7fef_ffff_ffff_ffff,
                0x3ff0_0000_0000_0000,
                0x7fef_ffff_ffff_ffff,
            ),
            (
                0xffef_ffff_ffff_ffff,
                0x3ff0_0000_0000_0000,
                0xffef_ffff_ffff_ffff,
            ),
            (
                0xc000_0000_0000_0000,
                0x4090_0400_0000_0000,
                0xfff0_0000_0000_0000,
            ),
            (
                0xc000_0000_0000_0000,
                0x4090_0000_0000_0000,
                0x7ff0_0000_0000_0000,
            ),
            // Below the smallest normal (`2**-1022` down to `2**-1075`, negative underflow
            // sign preservation, and subnormal bases normalized into negative exponents).
            (
                0x4000_0000_0000_0000,
                0xc08f_f000_0000_0000,
                0x0010_0000_0000_0000,
            ),
            (
                0x4000_0000_0000_0000,
                0xc08f_f800_0000_0000,
                0x0008_0000_0000_0000,
            ),
            (
                0x4024_0000_0000_0000,
                0xc073_4000_0000_0000,
                0x0007_30d6_7819_e8d2,
            ),
            (
                0x4024_0000_0000_0000,
                0xc073_6000_0000_0000,
                0x0000_1268_8b70_e62b,
            ),
            (
                0x4024_0000_0000_0000,
                0xc074_0000_0000_0000,
                0x0000_0000_0000_07e8,
            ),
            (
                0x4024_0000_0000_0000,
                0xc074_3000_0000_0000,
                0x0000_0000_0000_0002,
            ),
            (
                0x4000_0000_0000_0000,
                0xc090_c800_0000_0000,
                0x0000_0000_0000_0001,
            ),
            (
                0x4000_0000_0000_0000,
                0xc090_cc00_0000_0000,
                0x0000_0000_0000_0000,
            ),
            (
                0xc000_0000_0000_0000,
                0xc090_c400_0000_0000,
                0x8000_0000_0000_0002,
            ),
            (
                0xc000_0000_0000_0000,
                0xc090_cc00_0000_0000,
                0x8000_0000_0000_0000,
            ),
            (
                0x0000_0000_0000_0001,
                0x3ff0_0000_0000_0000,
                0x0000_0000_0000_0001,
            ),
            (
                0x0000_0000_0000_0001,
                0x3fe0_0000_0000_0000,
                0x1e60_0000_0000_0000,
            ),
            // Negative bases across odd/even integers, 2^53 parity, and subnormals.
            // Exercises `checkint` and `SIGN_BIAS` on both normal and special paths.
            (
                0xc058_c000_0000_0000,
                0x4022_0000_0000_0000,
                0xc3a9_5aee_3170_e8f9,
            ),
            (
                0xc058_c000_0000_0000,
                0x4020_0000_0000_0000,
                0x4340_6428_34a6_1550,
            ),
            (
                0xc00c_0000_0000_0000,
                0xc014_0000_0000_0000,
                0xbf5f_31d2_b366_47fc,
            ),
            (
                0xbfe8_0000_0000_0000,
                0x4059_4000_0000_0000,
                0xbd50_ed2f_b5f3_5a64,
            ),
            (
                0xbff0_0000_0000_0000,
                0x433f_ffff_ffff_ffff,
                0xbff0_0000_0000_0000,
            ),
            (
                0xbff0_0000_0000_0000,
                0x4340_0000_0000_0000,
                0x3ff0_0000_0000_0000,
            ),
            (
                0x8000_0000_0000_0001,
                0x3ff0_0000_0000_0000,
                0x8000_0000_0000_0001,
            ),
            // Bases next to 1 with large exponents (`(1 +- 1e-6)**1e6`, `(1 + 2^-52)**2^52`,
            // `(1 - 2^-53)**2^53`, and a subnormal landing at `(1 + 2^-52)**-3.25e18`).
            (
                0x3ff0_0001_0c6f_7a0b,
                0x412e_8480_0000_0000,
                0x4005_bf09_d4a0_f972,
            ),
            (
                0x3fef_fffd_e721_0be9,
                0x412e_8480_0000_0000,
                0x3fd7_8b55_70a9_0a47,
            ),
            (
                0x3ff0_0000_0000_0001,
                0x4330_0000_0000_0000,
                0x4005_bf0a_8b14_5769,
            ),
            (
                0x3fef_ffff_ffff_ffff,
                0x4340_0000_0000_0000,
                0x3fd7_8b56_362c_ef37,
            ),
            (
                0x3ff0_0000_0000_0001,
                0xc3c6_8d28_e3f0_0280,
                0x0000_0001_d939_ead4,
            ),
        ];

        for (base_bits, exp_bits, expected_bits) in cases {
            let base = f64::from_bits(base_bits);
            let exp = f64::from_bits(exp_bits);
            let got = pow(base, exp).to_bits();
            assert_eq!(
                got, expected_bits,
                "pow({base_bits:#018x}, {exp_bits:#018x}) = {got:#018x}, want {expected_bits:#018x}"
            );
        }
    }

    #[test]
    fn ecma_special_cases() {
        assert!(pow(1.0, f64::INFINITY).is_nan());
        assert!(pow(1.0, f64::NEG_INFINITY).is_nan());
        assert!(pow(-1.0, f64::INFINITY).is_nan());
        assert!(pow(-1.0, f64::NEG_INFINITY).is_nan());
        assert!(pow(1.0, f64::NAN).is_nan());
        assert_eq!(pow(f64::NAN, 0.0).to_bits(), 0x3ff0_0000_0000_0000);
        assert_eq!(pow(f64::NAN, -0.0).to_bits(), 0x3ff0_0000_0000_0000);
        assert!(pow(-2.0, 0.5).is_nan());
        assert!(pow(f64::NAN, 2.0).is_nan());
        assert_eq!(pow(-0.0, 0.5).to_bits(), 0);
        assert_eq!(pow(f64::NEG_INFINITY, 0.5), f64::INFINITY);
        assert_eq!(pow(f64::NEG_INFINITY, 2.0), f64::INFINITY);
        assert_eq!(pow(-0.0, 2.0).to_bits(), 0);
        assert_eq!(pow(-3.0, 2.0), 9.0);
        assert_eq!(pow(9.0, 0.5), 3.0);
        assert!(pow(-1.0, f64::from_bits(0x3bd0_0000_0000_0000)).is_nan());
        assert_eq!(
            pow(2.0, f64::from_bits(0x3bd0_0000_0000_0000)).to_bits(),
            0x3ff0_0000_0000_0000
        );
        assert_eq!(
            pow(f64::from_bits(0x3ff0_0000_0000_0001), 1e20).to_bits(),
            0x7ff0_0000_0000_0000
        );
        assert_eq!(
            pow(f64::from_bits(0x3fef_ffff_ffff_ffff), 1e20).to_bits(),
            0x0000_0000_0000_0000
        );
        assert_eq!(pow(-2.0, -10_001.0).to_bits(), 0x8000_0000_0000_0000);
        assert_eq!(pow(-2.0, 10_001.0).to_bits(), 0xfff0_0000_0000_0000);
        assert_eq!(pow(-0.0, -3.0).to_bits(), 0xfff0_0000_0000_0000);
        assert_eq!(pow(-0.0, 3.0).to_bits(), 0x8000_0000_0000_0000);
        assert_eq!(
            pow(f64::NEG_INFINITY, -3.0).to_bits(),
            0x8000_0000_0000_0000
        );
    }
}
