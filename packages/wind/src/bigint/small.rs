// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Infallible <=6-limb BigInt arithmetic and comparisons on stack buffers.
//! Avoids temporary Vec allocations and shrink reallocations on hot VM paths.

use core::cmp::Ordering;
#[cfg(not(target_pointer_width = "64"))]
use alloc::boxed::Box;

use super::arith::mul_wide;
#[cfg(any(not(target_arch = "x86_64"), test))]
use super::arith::{mul_wide_split, sqr_wide};
#[cfg(not(target_pointer_width = "64"))]
use super::inline_u64;
use super::{BigInt, BigUint, Limbs, Sign};

#[cfg(not(target_pointer_width = "64"))]
#[inline(always)]
fn read_small(mag: &BigUint) -> Option<([u64; 4], usize)> {
    match &mag.limbs {
        Limbs::Inline(0, 0) => Some(([0; 4], 0)),
        Limbs::Inline(lo, hi) => Some(([inline_u64(*lo, *hi), 0, 0, 0], 1)),
        Limbs::Heap(limbs) => match limbs.as_ref() {
            [a0, a1] => Some(([*a0, *a1, 0, 0], 2)),
            [a0, a1, a2] => Some(([*a0, *a1, *a2, 0], 3)),
            [a0, a1, a2, a3] => Some(([*a0, *a1, *a2, *a3], 4)),
            _ => None,
        },
    }
}

#[cfg(not(target_pointer_width = "64"))]
#[inline(always)]
fn read_small_6(mag: &BigUint) -> Option<([u64; 6], usize)> {
    match &mag.limbs {
        Limbs::Inline(0, 0) => Some(([0; 6], 0)),
        Limbs::Inline(lo, hi) => Some(([inline_u64(*lo, *hi), 0, 0, 0, 0, 0], 1)),
        Limbs::Heap(limbs) => match limbs.as_ref() {
            [a0, a1] => Some(([*a0, *a1, 0, 0, 0, 0], 2)),
            [a0, a1, a2] => Some(([*a0, *a1, *a2, 0, 0, 0], 3)),
            [a0, a1, a2, a3] => Some(([*a0, *a1, *a2, *a3, 0, 0], 4)),
            [a0, a1, a2, a3, a4] => Some(([*a0, *a1, *a2, *a3, *a4, 0], 5)),
            [a0, a1, a2, a3, a4, a5] => Some(([*a0, *a1, *a2, *a3, *a4, *a5], 6)),
            _ => None,
        },
    }
}

#[cfg(not(target_pointer_width = "64"))]
#[inline(always)]
fn finish_bigint(sign: Sign, buf: &[u64], mut len: usize) -> BigInt {
    while len > 0 && buf[len - 1] == 0 {
        len -= 1;
    }
    if len == 0 || sign == Sign::Zero {
        return BigInt::ZERO;
    }
    if len == 1 {
        return BigInt {
            sign,
            mag: BigUint::from(buf[0]),
        };
    }
    BigInt {
        sign,
        mag: BigUint {
            limbs: Limbs::Heap(Box::from(&buf[..len])),
        },
    }
}

#[cfg(target_pointer_width = "64")]
#[inline(always)]
fn finish_bigint(sign: Sign, buf: &[u64], mut len: usize) -> BigInt {
    while len > 0 && buf[len - 1] == 0 {
        len -= 1;
    }
    if len == 0 || sign == Sign::Zero {
        return BigInt::ZERO;
    }
    BigInt {
        sign,
        mag: BigUint {
            limbs: Limbs::from_trimmed_slice(&buf[..len]),
        },
    }
}

#[inline(always)]
fn negate_sign(sign: Sign) -> Sign {
    match sign {
        Sign::Plus => Sign::Minus,
        Sign::Minus => Sign::Plus,
        Sign::Zero => Sign::Zero,
    }
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
fn mac(acc: u64, a_lo: u64, a_hi: u64, b: u64, carry: u64) -> (u64, u64) {
    let b_lo = b & 0xffff_ffff;
    let b_hi = b >> 32;
    let t0 = b_lo * a_lo + (acc & 0xffff_ffff) + (carry & 0xffff_ffff);
    let m1 = (t0 >> 32) + (acc >> 32) + b_lo * a_hi;
    let m2 = (m1 & 0xffff_ffff) + (carry >> 32) + b_hi * a_lo;
    let lo = (t0 & 0xffff_ffff) | (m2 << 32);
    let hi = b_hi * a_hi + (m1 >> 32) + (m2 >> 32);
    (lo, hi)
}

#[inline(always)]
fn add_4(a: [u64; 4], b: [u64; 4]) -> [u64; 5] {
    let (s0, c0) = a[0].overflowing_add(b[0]);
    let (s1, c1a) = a[1].overflowing_add(b[1]);
    let (s1, c1b) = s1.overflowing_add(u64::from(c0));
    let (s2, c2a) = a[2].overflowing_add(b[2]);
    let (s2, c2b) = s2.overflowing_add(u64::from(c1a || c1b));
    let (s3, c3a) = a[3].overflowing_add(b[3]);
    let (s3, c3b) = s3.overflowing_add(u64::from(c2a || c2b));
    let r4 = u64::from(c3a || c3b);
    [s0, s1, s2, s3, r4]
}

#[inline(always)]
fn sub_4(hi: [u64; 4], lo: [u64; 4]) -> [u64; 4] {
    let (d0, b0) = hi[0].overflowing_sub(lo[0]);
    let (d1, b1a) = hi[1].overflowing_sub(lo[1]);
    let (d1, b1b) = d1.overflowing_sub(u64::from(b0));
    let (d2, b2a) = hi[2].overflowing_sub(lo[2]);
    let (d2, b2b) = d2.overflowing_sub(u64::from(b1a || b1b));
    let (d3, _b3a) = hi[3].overflowing_sub(lo[3]);
    let (d3, _b3b) = d3.overflowing_sub(u64::from(b2a || b2b));
    [d0, d1, d2, d3]
}

#[inline(always)]
fn cmp_4(a: &[u64; 4], b: &[u64; 4]) -> Ordering {
    (a[3], a[2], a[1], a[0]).cmp(&(b[3], b[2], b[1], b[0]))
}

#[inline(always)]
fn add_6(a: [u64; 6], b: [u64; 6]) -> [u64; 7] {
    let (s0, c0) = a[0].overflowing_add(b[0]);
    let (s1a, c1a) = a[1].overflowing_add(b[1]);
    let (s1, c1b) = s1a.overflowing_add(u64::from(c0));
    let (s2a, c2a) = a[2].overflowing_add(b[2]);
    let (s2, c2b) = s2a.overflowing_add(u64::from(c1a || c1b));
    let (s3a, c3a) = a[3].overflowing_add(b[3]);
    let (s3, c3b) = s3a.overflowing_add(u64::from(c2a || c2b));
    let (s4a, c4a) = a[4].overflowing_add(b[4]);
    let (s4, c4b) = s4a.overflowing_add(u64::from(c3a || c3b));
    let (s5a, c5a) = a[5].overflowing_add(b[5]);
    let (s5, c5b) = s5a.overflowing_add(u64::from(c4a || c4b));
    let r6 = u64::from(c5a || c5b);
    [s0, s1, s2, s3, s4, s5, r6]
}

#[inline(always)]
fn sub_6(hi: [u64; 6], lo: [u64; 6]) -> [u64; 6] {
    let (d0, b0) = hi[0].overflowing_sub(lo[0]);
    let (d1a, b1a) = hi[1].overflowing_sub(lo[1]);
    let (d1, b1b) = d1a.overflowing_sub(u64::from(b0));
    let (d2a, b2a) = hi[2].overflowing_sub(lo[2]);
    let (d2, b2b) = d2a.overflowing_sub(u64::from(b1a || b1b));
    let (d3a, b3a) = hi[3].overflowing_sub(lo[3]);
    let (d3, b3b) = d3a.overflowing_sub(u64::from(b2a || b2b));
    let (d4a, b4a) = hi[4].overflowing_sub(lo[4]);
    let (d4, b4b) = d4a.overflowing_sub(u64::from(b3a || b3b));
    let (d5a, b5a) = hi[5].overflowing_sub(lo[5]);
    let (d5, b5b) = d5a.overflowing_sub(u64::from(b4a || b4b));
    let _ = (b5a, b5b);
    [d0, d1, d2, d3, d4, d5]
}

#[inline(always)]
fn cmp_6(a: &[u64; 6], b: &[u64; 6]) -> Ordering {
    (a[5], a[4], a[3], a[2], a[1], a[0]).cmp(&(b[5], b[4], b[3], b[2], b[1], b[0]))
}

#[cfg(not(target_pointer_width = "64"))]
fn combine_small(a_sign: Sign, a_mag: &BigUint, b_sign: Sign, b_mag: &BigUint) -> Option<BigInt> {
    if a_sign == Sign::Zero {
        return Some(BigInt {
            sign: b_sign,
            mag: b_mag.clone(),
        });
    }
    if b_sign == Sign::Zero {
        return Some(BigInt {
            sign: a_sign,
            mag: a_mag.clone(),
        });
    }
    if let (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) = (&a_mag.limbs, &b_mag.limbs) {
        let a = inline_u64(*alo, *ahi);
        let b = inline_u64(*blo, *bhi);
        if a_sign == b_sign {
            let (lo, carry) = a.overflowing_add(b);
            let mag = if carry {
                BigUint {
                    limbs: Limbs::Heap(Box::new([lo, 1])),
                }
            } else {
                BigUint::from(lo)
            };
            return Some(BigInt { sign: a_sign, mag });
        }
        return Some(match a.cmp(&b) {
            Ordering::Equal => BigInt::ZERO,
            Ordering::Greater => BigInt {
                sign: a_sign,
                mag: BigUint::from(a - b),
            },
            Ordering::Less => BigInt {
                sign: b_sign,
                mag: BigUint::from(b - a),
            },
        });
    }
    if let (Some((a, a_len)), Some((b, b_len))) = (read_small(a_mag), read_small(b_mag)) {
        if a_sign == b_sign {
            let buf = add_4(a, b);
            return Some(finish_bigint(a_sign, &buf, a_len.max(b_len) + 1));
        }
        return Some(match cmp_4(&a, &b) {
            Ordering::Equal => BigInt::ZERO,
            Ordering::Greater => finish_bigint(a_sign, &sub_4(a, b), a_len),
            Ordering::Less => finish_bigint(b_sign, &sub_4(b, a), b_len),
        });
    }
    let (a, a_len) = read_small_6(a_mag)?;
    let (b, b_len) = read_small_6(b_mag)?;
    if a_sign == b_sign {
        let buf = add_6(a, b);
        return Some(finish_bigint(a_sign, &buf, a_len.max(b_len) + 1));
    }
    match cmp_6(&a, &b) {
        Ordering::Equal => Some(BigInt::ZERO),
        Ordering::Greater => Some(finish_bigint(a_sign, &sub_6(a, b), a_len)),
        Ordering::Less => Some(finish_bigint(b_sign, &sub_6(b, a), b_len)),
    }
}

#[cfg(target_pointer_width = "64")]
fn combine_small(a_sign: Sign, a_mag: &BigUint, b_sign: Sign, b_mag: &BigUint) -> Option<BigInt> {
    let (
        Limbs::Inline {
            limbs: a,
            len: a_len,
        },
        Limbs::Inline {
            limbs: b,
            len: b_len,
        },
    ) = (&a_mag.limbs, &b_mag.limbs)
    else {
        return None;
    };
    if a_sign == Sign::Zero {
        return Some(if b_sign == Sign::Zero {
            BigInt::ZERO
        } else {
            BigInt {
                sign: b_sign,
                mag: BigUint {
                    limbs: Limbs::Inline {
                        limbs: *b,
                        len: *b_len,
                    },
                },
            }
        });
    }
    if b_sign == Sign::Zero {
        return Some(BigInt {
            sign: a_sign,
            mag: BigUint {
                limbs: Limbs::Inline {
                    limbs: *a,
                    len: *a_len,
                },
            },
        });
    }
    let a_len = usize::from(*a_len);
    let b_len = usize::from(*b_len);
    if a_len == 1 && b_len == 1 {
        let av = a[0];
        let bv = b[0];
        if a_sign == b_sign {
            let (lo, carry) = av.overflowing_add(bv);
            return Some(BigInt {
                sign: a_sign,
                mag: BigUint::from_u64_pair(lo, u64::from(carry)),
            });
        }
        return Some(match av.cmp(&bv) {
            Ordering::Equal => BigInt::ZERO,
            Ordering::Greater => BigInt {
                sign: a_sign,
                mag: BigUint::from(av - bv),
            },
            Ordering::Less => BigInt {
                sign: b_sign,
                mag: BigUint::from(bv - av),
            },
        });
    }
    if a_len <= 4 && b_len <= 4 {
        let a4 = [a[0], a[1], a[2], a[3]];
        let b4 = [b[0], b[1], b[2], b[3]];
        if a_sign == b_sign {
            let s = add_4(a4, b4);
            return Some(BigInt::from_inline_limbs(
                a_sign,
                [s[0], s[1], s[2], s[3], s[4], 0],
            ));
        }
        return Some(match cmp_4(&a4, &b4) {
            Ordering::Equal => BigInt::ZERO,
            Ordering::Greater => {
                let d = sub_4(a4, b4);
                BigInt::from_inline_limbs(a_sign, [d[0], d[1], d[2], d[3], 0, 0])
            }
            Ordering::Less => {
                let d = sub_4(b4, a4);
                BigInt::from_inline_limbs(b_sign, [d[0], d[1], d[2], d[3], 0, 0])
            }
        });
    }
    if a_sign == b_sign {
        let buf = add_6(*a, *b);
        if buf[6] == 0 {
            return Some(BigInt::from_inline_limbs(
                a_sign,
                [buf[0], buf[1], buf[2], buf[3], buf[4], buf[5]],
            ));
        }
        return Some(BigInt {
            sign: a_sign,
            mag: BigUint {
                limbs: Limbs::from_heap_slice(&buf),
            },
        });
    }
    match cmp_6(a, b) {
        Ordering::Equal => Some(BigInt::ZERO),
        Ordering::Greater => Some(BigInt::from_inline_limbs(a_sign, sub_6(*a, *b))),
        Ordering::Less => Some(BigInt::from_inline_limbs(b_sign, sub_6(*b, *a))),
    }
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(never)]
pub(super) fn mul_4x4_portable(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
    let (a0_lo, a0_hi) = (a[0] & 0xffff_ffff, a[0] >> 32);
    let (c, r0) = mul_wide_split(b[0], a0_lo, a0_hi);
    let (r1, c) = mac(0, a0_lo, a0_hi, b[1], c);
    let (r2, c) = mac(0, a0_lo, a0_hi, b[2], c);
    let (r3, r4) = mac(0, a0_lo, a0_hi, b[3], c);
    let (a1_lo, a1_hi) = (a[1] & 0xffff_ffff, a[1] >> 32);
    let (r1, c) = mac(r1, a1_lo, a1_hi, b[0], 0);
    let (r2, c) = mac(r2, a1_lo, a1_hi, b[1], c);
    let (r3, c) = mac(r3, a1_lo, a1_hi, b[2], c);
    let (r4, r5) = mac(r4, a1_lo, a1_hi, b[3], c);
    let (a2_lo, a2_hi) = (a[2] & 0xffff_ffff, a[2] >> 32);
    let (r2, c) = mac(r2, a2_lo, a2_hi, b[0], 0);
    let (r3, c) = mac(r3, a2_lo, a2_hi, b[1], c);
    let (r4, c) = mac(r4, a2_lo, a2_hi, b[2], c);
    let (r5, r6) = mac(r5, a2_lo, a2_hi, b[3], c);
    let (a3_lo, a3_hi) = (a[3] & 0xffff_ffff, a[3] >> 32);
    let (r3, c) = mac(r3, a3_lo, a3_hi, b[0], 0);
    let (r4, c) = mac(r4, a3_lo, a3_hi, b[1], c);
    let (r5, c) = mac(r5, a3_lo, a3_hi, b[2], c);
    let (r6, r7) = mac(r6, a3_lo, a3_hi, b[3], c);
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(never)]
pub(super) fn sqr_4_portable(a: [u64; 4]) -> [u64; 8] {
    let (a0_lo, a0_hi) = (a[0] & 0xffff_ffff, a[0] >> 32);
    let (c, r1) = mul_wide_split(a[1], a0_lo, a0_hi);
    let (r2, c) = mac(0, a0_lo, a0_hi, a[2], c);
    let (r3, r4) = mac(0, a0_lo, a0_hi, a[3], c);
    let (a1_lo, a1_hi) = (a[1] & 0xffff_ffff, a[1] >> 32);
    let (r3, c) = mac(r3, a1_lo, a1_hi, a[2], 0);
    let (r4, r5) = mac(r4, a1_lo, a1_hi, a[3], c);
    let (a2_lo, a2_hi) = (a[2] & 0xffff_ffff, a[2] >> 32);
    let (r5, r6) = mac(r5, a2_lo, a2_hi, a[3], 0);
    let r7 = r6 >> 63;
    let r6 = (r6 << 1) | (r5 >> 63);
    let r5 = (r5 << 1) | (r4 >> 63);
    let r4 = (r4 << 1) | (r3 >> 63);
    let r3 = (r3 << 1) | (r2 >> 63);
    let r2 = (r2 << 1) | (r1 >> 63);
    let r1 = r1 << 1;
    let (p0_hi, r0) = sqr_wide(a[0]);
    let (r1, c) = r1.overflowing_add(p0_hi);
    let (p1_hi, p1_lo) = sqr_wide(a[1]);
    let (s, c1) = r2.overflowing_add(p1_lo);
    let (r2, c2) = s.overflowing_add(u64::from(c));
    let (s, c3) = r3.overflowing_add(p1_hi);
    let (r3, c4) = s.overflowing_add(u64::from(c1) + u64::from(c2));
    let c = u64::from(c3) + u64::from(c4);
    let (p2_hi, p2_lo) = sqr_wide(a[2]);
    let (s, c1) = r4.overflowing_add(p2_lo);
    let (r4, c2) = s.overflowing_add(c);
    let (s, c3) = r5.overflowing_add(p2_hi);
    let (r5, c4) = s.overflowing_add(u64::from(c1) + u64::from(c2));
    let c = u64::from(c3) + u64::from(c4);
    let (p3_hi, p3_lo) = sqr_wide(a[3]);
    let (s, c1) = r6.overflowing_add(p3_lo);
    let (r6, c2) = s.overflowing_add(c);
    let r7 = r7
        .wrapping_add(p3_hi)
        .wrapping_add(u64::from(c1) + u64::from(c2));
    [r0, r1, r2, r3, r4, r5, r6, r7]
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(never)]
pub(super) fn mul_6x6_portable(a: [u64; 6], b: [u64; 6]) -> [u64; 12] {
    let (a0_lo, a0_hi) = (a[0] & 0xffff_ffff, a[0] >> 32);
    let (c, r0) = mul_wide_split(b[0], a0_lo, a0_hi);
    let (r1, c) = mac(0, a0_lo, a0_hi, b[1], c);
    let (r2, c) = mac(0, a0_lo, a0_hi, b[2], c);
    let (r3, c) = mac(0, a0_lo, a0_hi, b[3], c);
    let (r4, c) = mac(0, a0_lo, a0_hi, b[4], c);
    let (r5, r6) = mac(0, a0_lo, a0_hi, b[5], c);
    let mut out = [r0, r1, r2, r3, r4, r5, r6, 0, 0, 0, 0, 0];
    macro_rules! pass {
        ($i:expr) => {{
            let x = a[$i];
            if x != 0 {
                let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
                let (lo, c) = mac(out[$i], x_lo, x_hi, b[0], 0);
                out[$i] = lo;
                let (lo, c) = mac(out[$i + 1], x_lo, x_hi, b[1], c);
                out[$i + 1] = lo;
                let (lo, c) = mac(out[$i + 2], x_lo, x_hi, b[2], c);
                out[$i + 2] = lo;
                let (lo, c) = mac(out[$i + 3], x_lo, x_hi, b[3], c);
                out[$i + 3] = lo;
                let (lo, c) = mac(out[$i + 4], x_lo, x_hi, b[4], c);
                out[$i + 4] = lo;
                let (lo, c) = mac(out[$i + 5], x_lo, x_hi, b[5], c);
                out[$i + 5] = lo;
                out[$i + 6] = c;
            }
        }};
    }
    pass!(1);
    pass!(2);
    pass!(3);
    pass!(4);
    pass!(5);
    out
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn mul_4x4(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
    mul_4x4_portable(a, b)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn mul_4x4(a: [u64; 4], b: [u64; 4]) -> [u64; 8] {
    super::wide::mul_4x4(a, b)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn sqr_4(a: [u64; 4]) -> [u64; 8] {
    sqr_4_portable(a)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn sqr_4(a: [u64; 4]) -> [u64; 8] {
    super::wide::sqr_4(a)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn mul_6x6(a: [u64; 6], b: [u64; 6]) -> [u64; 12] {
    mul_6x6_portable(a, b)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn mul_6x6(a: [u64; 6], b: [u64; 6]) -> [u64; 12] {
    super::wide::mul_6x6(a, b)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn sqr_small_slices_portable(a: &[u64]) -> ([u64; 12], usize) {
    let mut out = [0u64; 12];
    let n = a.len();
    for i in 0..n - 1 {
        let x = a[i];
        if x == 0 {
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let mut carry = 0u64;
        for (j, &y) in a[i + 1..].iter().enumerate() {
            let (lo, hi) = mac(out[2 * i + 1 + j], x_lo, x_hi, y, carry);
            out[2 * i + 1 + j] = lo;
            carry = hi;
        }
        out[i + n] = carry;
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..2 * n] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u64;
    for (pair, &x) in out[..2 * n].chunks_exact_mut(2).zip(a) {
        let (p_hi, p_lo) = sqr_wide(x);
        let (s0, c0) = pair[0].overflowing_add(p_lo);
        let (s0b, c1) = s0.overflowing_add(carry);
        pair[0] = s0b;
        let (s1, c2) = pair[1].overflowing_add(p_hi);
        let (s1b, c3) = s1.overflowing_add(u64::from(c0) + u64::from(c1));
        pair[1] = s1b;
        carry = u64::from(c2) + u64::from(c3);
    }
    debug_assert_eq!(carry, 0);
    (out, 2 * n)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn sqr_small_slices(a: &[u64]) -> ([u64; 12], usize) {
    sqr_small_slices_portable(a)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn sqr_small_slices(a: &[u64]) -> ([u64; 12], usize) {
    super::wide::sqr_small_slices(a)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn mul_small_slices_portable(a: &[u64], b: &[u64]) -> ([u64; 12], usize) {
    let mut out = [0u64; 12];
    if let Some((&x, rest)) = a.split_first() {
        if x != 0 {
            let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
            let mut carry = 0u64;
            for (slot, &y) in out[..b.len()].iter_mut().zip(b) {
                let (lo, hi) = mac(0, x_lo, x_hi, y, carry);
                *slot = lo;
                carry = hi;
            }
            out[b.len()] = carry;
        }
        for (offset, &x) in rest.iter().enumerate() {
            let i = offset + 1;
            if x == 0 {
                continue;
            }
            let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
            let mut carry = 0u64;
            for (j, &y) in b.iter().enumerate() {
                let (lo, hi) = mac(out[i + j], x_lo, x_hi, y, carry);
                out[i + j] = lo;
                carry = hi;
            }
            out[i + b.len()] = carry;
        }
    }
    (out, a.len() + b.len())
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn mul_small_slices(a: &[u64], b: &[u64]) -> ([u64; 12], usize) {
    mul_small_slices_portable(a, b)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn mul_small_slices(a: &[u64], b: &[u64]) -> ([u64; 12], usize) {
    super::wide::mul_small_slices(a, b)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn mul_small_by_u64_portable(sign: Sign, limbs: &[u64], scalar: u64) -> BigInt {
    let mut buf = [0u64; 7];
    let (s_lo, s_hi) = (scalar & 0xffff_ffff, scalar >> 32);
    let mut carry = 0u64;
    if s_hi == 0 {
        for (slot, &limb) in buf.iter_mut().zip(limbs) {
            let p0 = (limb & 0xffff_ffff) * s_lo;
            let p1 = (limb >> 32) * s_lo;
            let mid = (p0 >> 32) + (p1 & 0xffff_ffff);
            let prod_lo = (p0 & 0xffff_ffff) | (mid << 32);
            let prod_hi = (p1 >> 32) + (mid >> 32);
            let (lo, c) = prod_lo.overflowing_add(carry);
            *slot = lo;
            carry = prod_hi + u64::from(c);
        }
    } else {
        for (slot, &limb) in buf.iter_mut().zip(limbs) {
            let (prod_hi, prod_lo) = mul_wide_split(limb, s_lo, s_hi);
            let (lo, c) = prod_lo.overflowing_add(carry);
            *slot = lo;
            carry = prod_hi + u64::from(c);
        }
    }
    if carry != 0 {
        buf[limbs.len()] = carry;
    }
    finish_bigint(sign, &buf, limbs.len() + usize::from(carry != 0))
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn mul_small_by_u64(sign: Sign, limbs: &[u64], scalar: u64) -> BigInt {
    mul_small_by_u64_portable(sign, limbs, scalar)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn mul_small_by_u64(sign: Sign, limbs: &[u64], scalar: u64) -> BigInt {
    let mut buf = [0u64; 7];
    let carry = super::wide::mul_by_u64_into(limbs, scalar, &mut buf[..limbs.len()]);
    if carry != 0 {
        buf[limbs.len()] = carry;
    }
    finish_bigint(sign, &buf, limbs.len() + usize::from(carry != 0))
}

#[cfg(not(target_pointer_width = "64"))]
fn cmp_mag(a: &BigUint, b: &BigUint) -> Ordering {
    match (&a.limbs, &b.limbs) {
        (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
            inline_u64(*alo, *ahi).cmp(&inline_u64(*blo, *bhi))
        }
        (Limbs::Inline(..), Limbs::Heap(_)) => Ordering::Less,
        (Limbs::Heap(_), Limbs::Inline(..)) => Ordering::Greater,
        (Limbs::Heap(a), Limbs::Heap(b)) => {
            if a.len() != b.len() {
                return a.len().cmp(&b.len());
            }
            let mut i = a.len();
            while i > 0 {
                i -= 1;
                if a[i] != b[i] {
                    return a[i].cmp(&b[i]);
                }
            }
            Ordering::Equal
        }
    }
}

#[cfg(target_pointer_width = "64")]
fn cmp_mag(a: &BigUint, b: &BigUint) -> Ordering {
    let a = a.as_limbs();
    let b = b.as_limbs();
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    let mut i = a.len();
    while i > 0 {
        i -= 1;
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

// Outlines multi-limb product dispatch so ops::mul_slow stays compact instead of
// inlining repeated limb-slice construction across every branch.
#[cfg(target_pointer_width = "64")]
#[inline(never)]
fn mul_small_multi(sign: Sign, a: &[u64], b: &[u64], same: bool) -> BigInt {
    if same {
        if a.len() == 4 {
            let buf = sqr_4([a[0], a[1], a[2], a[3]]);
            return finish_bigint(sign, &buf, 8);
        }
        #[cfg(target_arch = "x86_64")]
        if a.len() == 6 {
            let buf = super::wide::sqr_6([a[0], a[1], a[2], a[3], a[4], a[5]]);
            return finish_bigint(sign, &buf, 12);
        }
        let (buf, len) = sqr_small_slices(a);
        return finish_bigint(sign, &buf, len);
    }
    if a.len() == 4 && b.len() == 4 {
        let buf = mul_4x4([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]]);
        return finish_bigint(sign, &buf, 8);
    }
    if a.len() == 6 && b.len() == 6 {
        let buf = mul_6x6(
            [a[0], a[1], a[2], a[3], a[4], a[5]],
            [b[0], b[1], b[2], b[3], b[4], b[5]],
        );
        return finish_bigint(sign, &buf, 12);
    }
    let (buf, len) = mul_small_slices(a, b);
    finish_bigint(sign, &buf, len)
}

impl BigInt {
    #[cfg(not(target_pointer_width = "64"))]
    #[inline(always)]
    pub(crate) fn is_one(&self) -> bool {
        self.sign == Sign::Plus && self.mag.limbs == Limbs::Inline(1, 0)
    }
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(crate) fn is_one(&self) -> bool {
        match &self.mag.limbs {
            Limbs::Inline { limbs, len: 1 } => self.sign == Sign::Plus && limbs[0] == 1,
            _ => false,
        }
    }

    pub(crate) fn try_add_small(&self, rhs: &BigInt) -> Option<BigInt> {
        combine_small(self.sign, &self.mag, rhs.sign, &rhs.mag)
    }

    pub(crate) fn try_sub_small(&self, rhs: &BigInt) -> Option<BigInt> {
        combine_small(self.sign, &self.mag, negate_sign(rhs.sign), &rhs.mag)
    }

    pub(crate) fn try_sub_i32_small(&self, step: i32) -> Option<BigInt> {
        if step == 0 {
            return Some(self.clone());
        }
        let b_sign = if step > 0 { Sign::Minus } else { Sign::Plus };
        let b_mag = BigUint::from(u64::from(step.unsigned_abs()));
        combine_small(self.sign, &self.mag, b_sign, &b_mag)
    }

    #[cfg(not(target_pointer_width = "64"))]
    pub(crate) fn try_mul_small(&self, rhs: &BigInt) -> Option<BigInt> {
        if self.is_zero() || rhs.is_zero() {
            return Some(BigInt::ZERO);
        }
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        match (&self.mag.limbs, &rhs.mag.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                let (hi, lo) = mul_wide(a, b);
                let mag = if hi == 0 {
                    BigUint::from(lo)
                } else {
                    BigUint {
                        limbs: Limbs::Heap(Box::new([lo, hi])),
                    }
                };
                Some(BigInt { sign, mag })
            }
            (Limbs::Heap(limbs), Limbs::Inline(lo, hi))
            | (Limbs::Inline(lo, hi), Limbs::Heap(limbs)) => {
                if limbs.len() > 6 {
                    return None;
                }
                Some(mul_small_by_u64(sign, limbs, inline_u64(*lo, *hi)))
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => {
                if a.len() > 6 || b.len() > 6 {
                    return None;
                }
                if core::ptr::eq(self, rhs) {
                    if a.len() == 4 {
                        let buf = sqr_4([a[0], a[1], a[2], a[3]]);
                        return Some(finish_bigint(sign, &buf, 8));
                    }
                    #[cfg(target_arch = "x86_64")]
                    if a.len() == 6 {
                        let buf = super::wide::sqr_6([a[0], a[1], a[2], a[3], a[4], a[5]]);
                        return Some(finish_bigint(sign, &buf, 12));
                    }
                    let (buf, len) = sqr_small_slices(a);
                    return Some(finish_bigint(sign, &buf, len));
                }
                if a.len() == 4 && b.len() == 4 {
                    let buf = mul_4x4([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]]);
                    return Some(finish_bigint(sign, &buf, 8));
                }
                if a.len() == 6 && b.len() == 6 {
                    let buf = mul_6x6(
                        [a[0], a[1], a[2], a[3], a[4], a[5]],
                        [b[0], b[1], b[2], b[3], b[4], b[5]],
                    );
                    return Some(finish_bigint(sign, &buf, 12));
                }
                let (buf, len) = mul_small_slices(a, b);
                Some(finish_bigint(sign, &buf, len))
            }
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub(crate) fn try_mul_small(&self, rhs: &BigInt) -> Option<BigInt> {
        if self.is_zero() || rhs.is_zero() {
            return Some(BigInt::ZERO);
        }
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        let (
            Limbs::Inline {
                limbs: a_buf,
                len: a_len,
            },
            Limbs::Inline {
                limbs: b_buf,
                len: b_len,
            },
        ) = (&self.mag.limbs, &rhs.mag.limbs)
        else {
            return None;
        };
        let a_len = usize::from(*a_len).min(super::INLINE_LIMBS);
        let b_len = usize::from(*b_len).min(super::INLINE_LIMBS);
        if a_len == 1 && b_len == 1 {
            let (hi, lo) = mul_wide(a_buf[0], b_buf[0]);
            return Some(BigInt {
                sign,
                mag: BigUint::from_u64_pair(lo, hi),
            });
        }
        if a_len == 1 {
            return Some(mul_small_by_u64(sign, &b_buf[..b_len], a_buf[0]));
        }
        if b_len == 1 {
            return Some(mul_small_by_u64(sign, &a_buf[..a_len], b_buf[0]));
        }
        Some(mul_small_multi(
            sign,
            &a_buf[..a_len],
            &b_buf[..b_len],
            core::ptr::eq(self, rhs),
        ))
    }

    pub(crate) fn cmp_fast(&self, other: &BigInt) -> Ordering {
        match self.sign.cmp(&other.sign) {
            Ordering::Equal => match self.sign {
                Sign::Minus => cmp_mag(&other.mag, &self.mag),
                _ => cmp_mag(&self.mag, &other.mag),
            },
            order => order,
        }
    }

    #[cfg(not(target_pointer_width = "64"))]
    pub(crate) fn eq_fast(&self, other: &BigInt) -> bool {
        if self.sign != other.sign {
            return false;
        }
        match (&self.mag.limbs, &other.mag.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => alo == blo && ahi == bhi,
            (Limbs::Heap(a), Limbs::Heap(b)) => a == b,
            _ => false,
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub(crate) fn eq_fast(&self, other: &BigInt) -> bool {
        if self.sign != other.sign {
            return false;
        }
        match (&self.mag.limbs, &other.mag.limbs) {
            (
                Limbs::Inline {
                    limbs: a,
                    len: a_len,
                },
                Limbs::Inline {
                    limbs: b,
                    len: b_len,
                },
            ) => a_len == b_len && a == b,
            (Limbs::Heap(a), Limbs::Heap(b)) => a == b,
            _ => false,
        }
    }

    pub(crate) fn cmp_i32(&self, n: i32) -> Ordering {
        let n_sign = match n.cmp(&0) {
            Ordering::Less => Sign::Minus,
            Ordering::Equal => Sign::Zero,
            Ordering::Greater => Sign::Plus,
        };
        match self.sign.cmp(&n_sign) {
            Ordering::Equal => match self.sign {
                Sign::Zero => Ordering::Equal,
                Sign::Plus => match self.mag.to_u64() {
                    Some(mag) => mag.cmp(&(n as u64)),
                    None => Ordering::Greater,
                },
                Sign::Minus => match self.mag.to_u64() {
                    Some(mag) => u64::from(n.unsigned_abs()).cmp(&mag),
                    None => Ordering::Less,
                },
            },
            order => order,
        }
    }
}
