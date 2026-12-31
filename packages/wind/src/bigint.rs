// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal signed and unsigned arbitrary-precision integers.

use core::cmp::Ordering;
use core::fmt;
use core::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Rem, Shl, Shr, Sub, SubAssign};
use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(test)]
use core::ops::{BitAnd, BitOr, BitXor, Not};
mod arith;
mod radix;
pub(crate) mod small;
#[cfg(target_arch = "x86_64")]
pub(crate) mod wide;
#[cfg(test)]
mod small_tests;
pub(crate) use arith::{mul_schoolbook_into, mul_wide, sqr_schoolbook_into, trim_slice};
pub use arith::U32Digits;
use arith::{
    add_limbs, any_low_bits, mul_by_u64, mul_limbs, shl_limbs, shr_limbs, sqr_limbs, sub_limbs,
};
#[cfg(not(target_pointer_width = "64"))]
use arith::{mul_small_heap, sqr_small_heap};
#[cfg(target_pointer_width = "64")]
use arith::{add_limbs_small, mul_by_u64_small, mul_small_limbs, sqr_small_limbs, sub_limbs_small};
#[cfg(test)]
use arith::mul_schoolbook;
pub const MAX_BIGINT_BITS: u64 = (1u64 << 30) - 64;
// 64-bit targets store up to 6 limbs inline (64-byte Option<BigInt>) to avoid malloc per op.
// 32-bit targets keep 1-limb 16-byte slots because larger copies hurt Wasm time and RAM.
#[cfg(target_pointer_width = "64")]
pub(crate) const INLINE_LIMBS: usize = 6;
#[cfg(all(not(target_pointer_width = "64"), test))]
pub(crate) const INLINE_LIMBS: usize = 1;
#[cfg(target_pointer_width = "64")]
const BITWISE_STACK_LIMBS: usize = INLINE_LIMBS + 1;
#[cfg(not(target_pointer_width = "64"))]
const BITWISE_STACK_LIMBS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BigIntOverflow;

pub(crate) fn try_vec_with_capacity(cap: usize) -> Result<Vec<u64>, BigIntOverflow> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).map_err(|_| BigIntOverflow)?;
    Ok(vec)
}

pub(crate) fn try_vec_zeroed(len: usize) -> Result<Vec<u64>, BigIntOverflow> {
    let mut vec = try_vec_with_capacity(len)?;
    vec.resize(len, 0);
    Ok(vec)
}

pub(crate) fn check_bits_within(bits: u64, limit: u64) -> Result<(), BigIntOverflow> {
    (bits <= limit).then_some(()).ok_or(BigIntOverflow)
}

pub(crate) fn check_bits(bits: u64) -> Result<(), BigIntOverflow> {
    check_bits_within(bits, MAX_BIGINT_BITS)
}

/// The sign of a [`BigInt`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Sign {
    Minus,
    Zero,
    Plus,
}
#[cfg(not(target_pointer_width = "64"))]
#[inline(always)]
const fn inline_u64(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

#[cfg(not(target_pointer_width = "64"))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Limbs {
    Inline(u32, u32),
    Heap(Box<[u64]>),
}
#[cfg(not(target_pointer_width = "64"))]
impl Limbs {
    fn from_vec(mut digits: Vec<u64>) -> Self {
        while digits.last() == Some(&0) {
            digits.pop();
        }
        match digits.as_slice() {
            [] => Limbs::Inline(0, 0),
            &[v] => Limbs::Inline(v as u32, (v >> 32) as u32),
            _ => Limbs::Heap(digits.into_boxed_slice()),
        }
    }
}

// Unused trailing limbs stay zero so derived Eq/Hash and fixed-width readers stay exact.
// Heap always holds > INLINE_LIMBS limbs, keeping every magnitude representation unique.
#[cfg(target_pointer_width = "64")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Limbs {
    Inline { limbs: [u64; INLINE_LIMBS], len: u8 },
    Heap(Box<[u64]>),
}
#[cfg(target_pointer_width = "64")]
impl Limbs {
    #[inline(always)]
    const fn from_u64(value: u64) -> Self {
        if value == 0 {
            Limbs::Inline {
                limbs: [0; INLINE_LIMBS],
                len: 0,
            }
        } else {
            Limbs::Inline {
                limbs: [value, 0, 0, 0, 0, 0],
                len: 1,
            }
        }
    }
    #[inline(always)]
    const fn from_u64_pair(lo: u64, hi: u64) -> Self {
        if hi == 0 {
            Limbs::from_u64(lo)
        } else {
            Limbs::Inline {
                limbs: [lo, hi, 0, 0, 0, 0],
                len: 2,
            }
        }
    }
    #[cold]
    #[inline(never)]
    fn from_heap_slice(trimmed: &[u64]) -> Self {
        Limbs::Heap(Box::from(trimmed))
    }
    // Explicit 0..=6 matching writes inline limbs in registers instead of emitting
    // runtime-length libc memset and memcpy calls for every small BigInt result.
    #[inline(always)]
    fn from_trimmed_slice(trimmed: &[u64]) -> Self {
        match *trimmed {
            [] => Limbs::Inline {
                limbs: [0; INLINE_LIMBS],
                len: 0,
            },
            [a0] => Limbs::Inline {
                limbs: [a0, 0, 0, 0, 0, 0],
                len: 1,
            },
            [a0, a1] => Limbs::Inline {
                limbs: [a0, a1, 0, 0, 0, 0],
                len: 2,
            },
            [a0, a1, a2] => Limbs::Inline {
                limbs: [a0, a1, a2, 0, 0, 0],
                len: 3,
            },
            [a0, a1, a2, a3] => Limbs::Inline {
                limbs: [a0, a1, a2, a3, 0, 0],
                len: 4,
            },
            [a0, a1, a2, a3, a4] => Limbs::Inline {
                limbs: [a0, a1, a2, a3, a4, 0],
                len: 5,
            },
            [a0, a1, a2, a3, a4, a5] => Limbs::Inline {
                limbs: [a0, a1, a2, a3, a4, a5],
                len: 6,
            },
            _ => Limbs::from_heap_slice(trimmed),
        }
    }
    fn from_vec(mut digits: Vec<u64>) -> Self {
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.len() <= INLINE_LIMBS {
            Limbs::from_trimmed_slice(&digits)
        } else {
            Limbs::Heap(digits.into_boxed_slice())
        }
    }
}

/// An unsigned arbitrary-precision integer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigUint {
    limbs: Limbs,
}

impl BigUint {
    #[cfg(not(target_pointer_width = "64"))]
    pub const ZERO: BigUint = BigUint {
        limbs: Limbs::Inline(0, 0),
    };
    #[cfg(not(target_pointer_width = "64"))]
    pub const ONE: BigUint = BigUint {
        limbs: Limbs::Inline(1, 0),
    };
    #[cfg(target_pointer_width = "64")]
    pub const ZERO: BigUint = BigUint {
        limbs: Limbs::from_u64(0),
    };
    #[cfg(target_pointer_width = "64")]
    pub const ONE: BigUint = BigUint {
        limbs: Limbs::from_u64(1),
    };
    pub fn new(digits: Vec<u32>) -> BigUint {
        let mut limbs = Vec::with_capacity(digits.len().div_ceil(2));
        for pair in digits.chunks(2) {
            let hi = u64::from(pair.get(1).copied().unwrap_or(0));
            limbs.push(u64::from(pair[0]) | (hi << 32));
        }
        BigUint::from_u64_vec(limbs)
    }
    pub(crate) fn from_u64_vec(digits: Vec<u64>) -> BigUint {
        BigUint {
            limbs: Limbs::from_vec(digits),
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    fn from_u64_pair(lo: u64, hi: u64) -> BigUint {
        if hi == 0 {
            BigUint::from(lo)
        } else {
            BigUint {
                limbs: Limbs::Heap(Box::new([lo, hi])),
            }
        }
    }
    #[cfg(target_pointer_width = "64")]
    fn from_u64_pair(lo: u64, hi: u64) -> BigUint {
        BigUint {
            limbs: Limbs::from_u64_pair(lo, hi),
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    fn from_heap_limbs(limbs: Box<[u64]>) -> BigUint {
        BigUint {
            limbs: Limbs::Heap(limbs),
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub(crate) fn try_from_u64_slice(limbs: &[u64]) -> Result<BigUint, BigIntOverflow> {
        match arith::trim_slice(limbs) {
            [] => Ok(BigUint::ZERO),
            &[v] => Ok(BigUint::from(v)),
            trimmed => Ok(BigUint {
                limbs: Limbs::Heap(Box::from(trimmed)),
            }),
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub(crate) fn try_from_u64_slice(limbs: &[u64]) -> Result<BigUint, BigIntOverflow> {
        Ok(BigUint {
            limbs: Limbs::from_trimmed_slice(arith::trim_slice(limbs)),
        })
    }
    pub(crate) fn from_u64_slice(limbs: &[u64]) -> BigUint {
        BigUint::try_from_u64_slice(limbs).expect("BigInt overflow")
    }
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(crate) fn as_limbs(&self) -> &[u64] {
        match &self.limbs {
            Limbs::Inline { limbs, len } => &limbs[..usize::from(*len).min(INLINE_LIMBS)],
            Limbs::Heap(data) => data,
        }
    }
    // Returns the limb slice for magnitudes >= 2^64 without assuming heap backing on 64-bit.
    // On 32-bit only Limbs::Heap has >= 2 limbs, keeping the compiled Wasm path unchanged.
    #[cfg(not(target_pointer_width = "64"))]
    #[inline(always)]
    pub(crate) fn multi_limbs(&self) -> Option<&[u64]> {
        match &self.limbs {
            Limbs::Inline(..) => None,
            Limbs::Heap(data) => Some(data),
        }
    }
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(crate) fn multi_limbs(&self) -> Option<&[u64]> {
        match &self.limbs {
            Limbs::Inline { limbs, len } if *len >= 2 => {
                Some(&limbs[..usize::from(*len).min(INLINE_LIMBS)])
            }
            Limbs::Inline { .. } => None,
            Limbs::Heap(data) => Some(data),
        }
    }
    #[cfg(test)]
    #[cfg(not(target_pointer_width = "64"))]
    pub(crate) fn heap_limbs(&self) -> Option<&[u64]> {
        match &self.limbs {
            Limbs::Inline(..) => None,
            Limbs::Heap(data) => Some(data),
        }
    }
    #[cfg(test)]
    #[cfg(target_pointer_width = "64")]
    pub(crate) fn heap_limbs(&self) -> Option<&[u64]> {
        match &self.limbs {
            Limbs::Inline { .. } => None,
            Limbs::Heap(data) => Some(data),
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub(crate) fn low_u64(&self) -> u64 {
        match &self.limbs {
            Limbs::Inline(lo, hi) => inline_u64(*lo, *hi),
            Limbs::Heap(data) => data[0],
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub(crate) fn low_u64(&self) -> u64 {
        match &self.limbs {
            Limbs::Inline { limbs, .. } => limbs[0],
            Limbs::Heap(data) => data[0],
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    fn limb_at(&self, index: usize) -> u64 {
        match &self.limbs {
            Limbs::Inline(0, 0) => 0,
            Limbs::Inline(lo, hi) => {
                if index == 0 {
                    inline_u64(*lo, *hi)
                } else {
                    0
                }
            }
            Limbs::Heap(data) => data.get(index).copied().unwrap_or(0),
        }
    }
    #[cfg(target_pointer_width = "64")]
    fn limb_at(&self, index: usize) -> u64 {
        self.as_limbs().get(index).copied().unwrap_or(0)
    }
    #[cfg(not(target_pointer_width = "64"))]
    #[inline(always)]
    pub(crate) fn with_u64_limbs<R>(&self, f: impl FnOnce(&[u64]) -> R) -> R {
        match &self.limbs {
            Limbs::Inline(0, 0) => f(&[]),
            Limbs::Inline(lo, hi) => {
                let word = inline_u64(*lo, *hi);
                f(core::slice::from_ref(&word))
            }
            Limbs::Heap(data) => f(data),
        }
    }
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(crate) fn with_u64_limbs<R>(&self, f: impl FnOnce(&[u64]) -> R) -> R {
        f(self.as_limbs())
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub(super) fn limb_len(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(0, 0) => 0,
            Limbs::Inline(..) => 1,
            Limbs::Heap(data) => data.len(),
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub(super) fn limb_len(&self) -> usize {
        match &self.limbs {
            Limbs::Inline { len, .. } => usize::from(*len),
            Limbs::Heap(data) => data.len(),
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn is_zero(&self) -> bool {
        matches!(self.limbs, Limbs::Inline(0, 0))
    }
    #[cfg(target_pointer_width = "64")]
    pub fn is_zero(&self) -> bool {
        matches!(self.limbs, Limbs::Inline { len: 0, .. })
    }
    pub fn bits(&self) -> u64 {
        self.with_u64_limbs(|digits| match digits.last() {
            None => 0,
            Some(&top) => (digits.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros()),
        })
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn limb_bytes(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(..) => 0,
            Limbs::Heap(data) => data.len() * core::mem::size_of::<u64>(),
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub fn limb_bytes(&self) -> usize {
        match &self.limbs {
            Limbs::Inline { .. } => 0,
            Limbs::Heap(data) => data.len() * core::mem::size_of::<u64>(),
        }
    }
    pub fn bit(&self, bit: u64) -> bool {
        let Ok(index) = usize::try_from(bit / 64) else {
            return false;
        };
        self.with_u64_limbs(|digits| {
            digits
                .get(index)
                .is_some_and(|&limb| (limb >> (bit % 64)) & 1 != 0)
        })
    }
    fn bit_sub_one(&self, bit: u64) -> bool {
        let Ok(index) = usize::try_from(bit / 64) else {
            return false;
        };
        let offset = (bit % 64) as u32;
        let mut lowest = 0usize;
        while self.limb_at(lowest) == 0 {
            lowest += 1;
        }
        if index < lowest {
            return true;
        }
        if index == lowest {
            return (self.limb_at(lowest).wrapping_sub(1) >> offset) & 1 != 0;
        }
        (self.limb_at(index) >> offset) & 1 != 0
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn iter_u32_digits(&self) -> U32Digits<'_> {
        match &self.limbs {
            Limbs::Inline(lo, hi) => U32Digits::from_inline(*lo, *hi),
            Limbs::Heap(data) => U32Digits::from_heap(data),
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub fn iter_u32_digits(&self) -> U32Digits<'_> {
        U32Digits::from_limbs(self.as_limbs())
    }
    pub fn to_u64_digits(&self) -> Vec<u64> {
        self.with_u64_limbs(<[u64]>::to_vec)
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn to_u64(&self) -> Option<u64> {
        match &self.limbs {
            Limbs::Inline(lo, hi) => Some(inline_u64(*lo, *hi)),
            Limbs::Heap(_) => None,
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub fn to_u64(&self) -> Option<u64> {
        match &self.limbs {
            Limbs::Inline { limbs, len } if *len <= 1 => Some(limbs[0]),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        self.to_u64()
    }
    fn from_u128(value: u128) -> BigUint {
        if let Ok(small) = u64::try_from(value) {
            return BigUint::from(small);
        }
        BigUint::from_u64_pair(value as u64, (value >> 64) as u64)
    }
    pub fn pow(&self, exponent: u32) -> BigUint {
        self.checked_pow(exponent).expect("BigInt overflow")
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_sqr(&self) -> Result<BigUint, BigIntOverflow> {
        match &self.limbs {
            Limbs::Inline(lo, hi) => {
                let a = inline_u64(*lo, *hi);
                let (hi, lo) = mul_wide(a, a);
                Ok(BigUint::from_u64_pair(lo, hi))
            }
            Limbs::Heap(a) => {
                if a.len() <= 10 {
                    return Ok(BigUint::from_heap_limbs(sqr_small_heap(a)));
                }
                let fits_by_limbs = (a.len() as u64).saturating_mul(128) <= MAX_BIGINT_BITS;
                if !fits_by_limbs {
                    check_bits(self.bits().saturating_mul(2).saturating_sub(1))?;
                }
                let out = BigUint::from_u64_vec(sqr_limbs(a)?);
                if !fits_by_limbs {
                    check_bits(out.bits())?;
                }
                Ok(out)
            }
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_sqr(&self) -> Result<BigUint, BigIntOverflow> {
        let a = self.as_limbs();
        match a {
            [] => Ok(BigUint::ZERO),
            &[v] => {
                let (hi, lo) = mul_wide(v, v);
                Ok(BigUint::from_u64_pair(lo, hi))
            }
            _ if a.len() <= 10 => Ok(BigUint {
                limbs: sqr_small_limbs(a),
            }),
            _ => {
                let fits_by_limbs = (a.len() as u64).saturating_mul(128) <= MAX_BIGINT_BITS;
                if !fits_by_limbs {
                    check_bits(self.bits().saturating_mul(2).saturating_sub(1))?;
                }
                let out = BigUint::from_u64_vec(sqr_limbs(a)?);
                if !fits_by_limbs {
                    check_bits(out.bits())?;
                }
                Ok(out)
            }
        }
    }
    pub fn checked_pow(&self, mut exponent: u32) -> Result<BigUint, BigIntOverflow> {
        if exponent == 0 {
            return Ok(BigUint::ONE);
        }
        if exponent == 1 {
            return Ok(self.clone());
        }
        if exponent == 2 {
            return self.checked_sqr();
        }
        let mut base = self.clone();
        let mut result = BigUint::ONE;
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = if result == BigUint::ONE {
                    base.clone()
                } else {
                    result.checked_mul(&base)?
                };
            }
            exponent >>= 1;
            if exponent > 0 {
                base = base.checked_sqr()?;
            }
        }
        Ok(result)
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_add(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let limbs = match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                return Ok(BigUint::from_u128(u128::from(a) + u128::from(b)));
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => add_limbs(a, b)?,
            (Limbs::Heap(a), _) => rhs.with_u64_limbs(|b| add_limbs(a, b))?,
            (_, Limbs::Heap(b)) => self.with_u64_limbs(|a| add_limbs(a, b))?,
        };
        let out = BigUint::from_u64_vec(limbs);
        check_bits(out.bits())?;
        Ok(out)
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_add(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let a = self.as_limbs();
        let b = rhs.as_limbs();
        if a.len() <= 1 && b.len() <= 1 {
            return Ok(BigUint::from_u128(
                u128::from(self.low_u64()) + u128::from(rhs.low_u64()),
            ));
        }
        if a.len() <= INLINE_LIMBS && b.len() <= INLINE_LIMBS {
            return Ok(BigUint {
                limbs: add_limbs_small(a, b),
            });
        }
        let limbs = add_limbs(a, b)?;
        let out = BigUint::from_u64_vec(limbs);
        check_bits(out.bits())?;
        Ok(out)
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_sub(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let limbs = match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                if a < b {
                    return Err(BigIntOverflow);
                }
                return Ok(BigUint::from(a - b));
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => sub_limbs(a, b)?,
            (Limbs::Heap(a), _) => rhs.with_u64_limbs(|b| sub_limbs(a, b))?,
            (_, Limbs::Heap(b)) => self.with_u64_limbs(|a| sub_limbs(a, b))?,
        };
        Ok(BigUint::from_u64_vec(limbs))
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_sub(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let a = self.as_limbs();
        let b = rhs.as_limbs();
        if a.len() <= 1 && b.len() <= 1 {
            let av = self.low_u64();
            let bv = rhs.low_u64();
            if av < bv {
                return Err(BigIntOverflow);
            }
            return Ok(BigUint::from(av - bv));
        }
        if a.len() <= INLINE_LIMBS {
            return Ok(BigUint {
                limbs: sub_limbs_small(a, b)?,
            });
        }
        let limbs = sub_limbs(a, b)?;
        Ok(BigUint::from_u64_vec(limbs))
    }
    #[cfg(not(target_pointer_width = "64"))]
    fn checked_mul_scalar(limbs: &[u64], scalar: u64) -> Result<BigUint, BigIntOverflow> {
        let fits_by_limbs = (limbs.len() as u64 + 1).saturating_mul(64) <= MAX_BIGINT_BITS;
        if !fits_by_limbs {
            let top = limbs[limbs.len() - 1];
            let bits = (limbs.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros());
            let scalar_bits = u64::from(64 - scalar.leading_zeros());
            check_bits((bits + scalar_bits).saturating_sub(1))?;
        }
        let out = BigUint::from_u64_vec(mul_by_u64(limbs, scalar)?);
        if !fits_by_limbs {
            check_bits(out.bits())?;
        }
        Ok(out)
    }
    #[cfg(target_pointer_width = "64")]
    fn checked_mul_scalar(limbs: &[u64], scalar: u64) -> Result<BigUint, BigIntOverflow> {
        if limbs.len() <= INLINE_LIMBS {
            return Ok(BigUint {
                limbs: mul_by_u64_small(limbs, scalar),
            });
        }
        let fits_by_limbs = (limbs.len() as u64 + 1).saturating_mul(64) <= MAX_BIGINT_BITS;
        if !fits_by_limbs {
            let top = limbs[limbs.len() - 1];
            let bits = (limbs.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros());
            let scalar_bits = u64::from(64 - scalar.leading_zeros());
            check_bits((bits + scalar_bits).saturating_sub(1))?;
        }
        let out = BigUint::from_u64_vec(mul_by_u64(limbs, scalar)?);
        if !fits_by_limbs {
            check_bits(out.bits())?;
        }
        Ok(out)
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_mul(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                let (hi, lo) = mul_wide(a, b);
                Ok(BigUint::from_u64_pair(lo, hi))
            }
            (Limbs::Inline(lo, hi), Limbs::Heap(data)) => {
                Self::checked_mul_scalar(data, inline_u64(*lo, *hi))
            }
            (Limbs::Heap(data), Limbs::Inline(lo, hi)) => {
                Self::checked_mul_scalar(data, inline_u64(*lo, *hi))
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => {
                if core::ptr::eq(self, rhs) {
                    return self.checked_sqr();
                }
                if a.len() + b.len() <= 20 {
                    return Ok(BigUint::from_heap_limbs(mul_small_heap(a, b)));
                }
                let fits_by_limbs =
                    (a.len() as u64 + b.len() as u64).saturating_mul(64) <= MAX_BIGINT_BITS;
                if !fits_by_limbs {
                    check_bits((self.bits() + rhs.bits()).saturating_sub(1))?;
                }
                let out = BigUint::from_u64_vec(mul_limbs(a, b)?);
                if !fits_by_limbs {
                    check_bits(out.bits())?;
                }
                Ok(out)
            }
        }
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_mul(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let a = self.as_limbs();
        let b = rhs.as_limbs();
        if a.is_empty() || b.is_empty() {
            return Ok(BigUint::ZERO);
        }
        if a.len() == 1 && b.len() == 1 {
            let (hi, lo) = mul_wide(a[0], b[0]);
            return Ok(BigUint::from_u64_pair(lo, hi));
        }
        if a.len() == 1 {
            return Self::checked_mul_scalar(b, a[0]);
        }
        if b.len() == 1 {
            return Self::checked_mul_scalar(a, b[0]);
        }
        if core::ptr::eq(self, rhs) {
            return self.checked_sqr();
        }
        if a.len() + b.len() <= 20 {
            return Ok(BigUint {
                limbs: mul_small_limbs(a, b),
            });
        }
        let fits_by_limbs = (a.len() as u64 + b.len() as u64).saturating_mul(64) <= MAX_BIGINT_BITS;
        if !fits_by_limbs {
            check_bits((self.bits() + rhs.bits()).saturating_sub(1))?;
        }
        let out = BigUint::from_u64_vec(mul_limbs(a, b)?);
        if !fits_by_limbs {
            check_bits(out.bits())?;
        }
        Ok(out)
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_shl(&self, shift: u64) -> Result<BigUint, BigIntOverflow> {
        if shift == 0 || self.is_zero() {
            return Ok(self.clone());
        }
        check_bits(self.bits().checked_add(shift).ok_or(BigIntOverflow)?)?;
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            let lo = a << shift;
            let hi = a >> (64 - shift);
            return Ok(BigUint::from_u64_pair(lo, hi));
        }
        let limbs = self.with_u64_limbs(|limbs| shl_limbs(limbs, shift))?;
        Ok(BigUint::from_u64_vec(limbs))
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_shl(&self, shift: u64) -> Result<BigUint, BigIntOverflow> {
        if shift == 0 || self.is_zero() {
            return Ok(self.clone());
        }
        let limbs = self.as_limbs();
        let fits_by_limbs = (limbs.len() as u64)
            .saturating_mul(64)
            .saturating_add(shift)
            <= MAX_BIGINT_BITS;
        if !fits_by_limbs {
            check_bits(self.bits().checked_add(shift).ok_or(BigIntOverflow)?)?;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = (shift % 64) as u32;
        let top_carry = bit_shift != 0 && (limbs[limbs.len() - 1] >> (64 - bit_shift)) != 0;
        let out_len = word_shift + limbs.len() + usize::from(top_carry);
        if out_len <= INLINE_LIMBS {
            let mut out = [0u64; INLINE_LIMBS];
            if bit_shift == 0 {
                out[word_shift..word_shift + limbs.len()].copy_from_slice(limbs);
            } else {
                let mut carry = 0u64;
                for (i, &limb) in limbs.iter().enumerate() {
                    out[word_shift + i] = (limb << bit_shift) | carry;
                    carry = limb >> (64 - bit_shift);
                }
                if top_carry {
                    out[word_shift + limbs.len()] = carry;
                }
            }
            return Ok(BigUint {
                limbs: Limbs::Inline {
                    limbs: out,
                    len: out_len as u8,
                },
            });
        }
        let limbs = shl_limbs(limbs, shift)?;
        Ok(BigUint::from_u64_vec(limbs))
    }
    #[cfg(not(target_pointer_width = "64"))]
    pub fn checked_shr(&self, shift: u64) -> Result<BigUint, BigIntOverflow> {
        if shift == 0 {
            return Ok(self.clone());
        }
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            return Ok(BigUint::from(a >> shift));
        }
        let limbs = self.with_u64_limbs(|limbs| shr_limbs(limbs, shift));
        Ok(BigUint::from_u64_vec(limbs))
    }
    #[cfg(target_pointer_width = "64")]
    pub fn checked_shr(&self, shift: u64) -> Result<BigUint, BigIntOverflow> {
        if shift == 0 {
            return Ok(self.clone());
        }
        let limbs = self.as_limbs();
        let word_shift = shift / 64;
        if word_shift >= limbs.len() as u64 {
            return Ok(BigUint::ZERO);
        }
        let src = &limbs[word_shift as usize..];
        let bit_shift = (shift % 64) as u32;
        let out_len = if bit_shift == 0 {
            src.len()
        } else {
            src.len() - usize::from((src[src.len() - 1] >> bit_shift) == 0)
        };
        if out_len == 0 {
            return Ok(BigUint::ZERO);
        }
        if out_len <= INLINE_LIMBS {
            let mut out = [0u64; INLINE_LIMBS];
            if bit_shift == 0 {
                out[..out_len].copy_from_slice(src);
            } else {
                let inv = 64 - bit_shift;
                for i in 0..src.len() - 1 {
                    out[i] = (src[i] >> bit_shift) | (src[i + 1] << inv);
                }
                if out_len == src.len() {
                    out[src.len() - 1] = src[src.len() - 1] >> bit_shift;
                }
            }
            return Ok(BigUint {
                limbs: Limbs::Inline {
                    limbs: out,
                    len: out_len as u8,
                },
            });
        }
        let limbs = shr_limbs(limbs, shift);
        Ok(BigUint::from_u64_vec(limbs))
    }
}

impl Default for BigUint {
    fn default() -> BigUint {
        BigUint::ZERO
    }
}
#[cfg(not(target_pointer_width = "64"))]
impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        match (&self.limbs, &other.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                inline_u64(*alo, *ahi).cmp(&inline_u64(*blo, *bhi))
            }
            (Limbs::Inline(..), Limbs::Heap(_)) => Ordering::Less,
            (Limbs::Heap(_), Limbs::Inline(..)) => Ordering::Greater,
            (Limbs::Heap(a), Limbs::Heap(b)) => a
                .len()
                .cmp(&b.len())
                .then_with(|| a.iter().rev().cmp(b.iter().rev())),
        }
    }
}
#[cfg(target_pointer_width = "64")]
impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        let a = self.as_limbs();
        let b = other.as_limbs();
        a.len()
            .cmp(&b.len())
            .then_with(|| a.iter().rev().cmp(b.iter().rev()))
    }
}
impl PartialOrd for BigUint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl fmt::Display for BigUint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_str_radix(10))
    }
}
#[cfg(not(target_pointer_width = "64"))]
impl From<u64> for BigUint {
    fn from(value: u64) -> BigUint {
        BigUint {
            limbs: Limbs::Inline(value as u32, (value >> 32) as u32),
        }
    }
}
#[cfg(target_pointer_width = "64")]
impl From<u64> for BigUint {
    fn from(value: u64) -> BigUint {
        BigUint {
            limbs: Limbs::from_u64(value),
        }
    }
}
impl From<u128> for BigUint {
    fn from(value: u128) -> BigUint {
        BigUint::from_u128(value)
    }
}
macro_rules! biguint_from_small {
    ($($ty:ty),* $(,)?) => {
        $(impl From<$ty> for BigUint {
            fn from(value: $ty) -> BigUint { BigUint::from(u64::from(value)) }
        })*
    };
}
biguint_from_small!(u8, u16, u32);
impl From<usize> for BigUint {
    fn from(value: usize) -> BigUint {
        BigUint::from(value as u64)
    }
}
impl TryFrom<&BigUint> for u64 {
    type Error = ();
    fn try_from(value: &BigUint) -> Result<u64, ()> {
        value.to_u64().ok_or(())
    }
}
impl TryFrom<&BigUint> for u32 {
    type Error = ();
    fn try_from(value: &BigUint) -> Result<u32, ()> {
        u32::try_from(u64::try_from(value)?).map_err(|_| ())
    }
}

/// A signed arbitrary-precision integer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigInt {
    sign: Sign,
    mag: BigUint,
}
#[cfg(not(target_pointer_width = "64"))]
const _: () = crate::platform::assert_size_32::<Option<BigInt>>(16);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<Option<BigInt>>() == 64);

impl BigInt {
    pub const ZERO: BigInt = BigInt {
        sign: Sign::Zero,
        mag: BigUint::ZERO,
    };
    pub const ONE: BigInt = BigInt {
        sign: Sign::Plus,
        mag: BigUint::ONE,
    };
    pub const NEG_ONE: BigInt = BigInt {
        sign: Sign::Minus,
        mag: BigUint::ONE,
    };
    pub fn new(sign: Sign, digits: Vec<u32>) -> BigInt {
        BigInt::from_biguint(sign, BigUint::new(digits))
    }
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    pub(crate) fn from_inline_limbs(sign: Sign, limbs: [u64; INLINE_LIMBS]) -> BigInt {
        if sign == Sign::Zero {
            return BigInt::ZERO;
        }
        let mut len = INLINE_LIMBS;
        while len > 0 && limbs[len - 1] == 0 {
            len -= 1;
        }
        if len == 0 {
            return BigInt::ZERO;
        }
        BigInt {
            sign,
            mag: BigUint {
                limbs: Limbs::Inline {
                    limbs,
                    len: len as u8,
                },
            },
        }
    }
    #[cfg_attr(target_pointer_width = "64", inline)]
    pub(crate) fn try_from_u64_slice(sign: Sign, limbs: &[u64]) -> Result<BigInt, BigIntOverflow> {
        if sign == Sign::Zero {
            return Ok(BigInt::ZERO);
        }
        let trimmed = arith::trim_slice(limbs);
        if trimmed.is_empty() {
            return Ok(BigInt::ZERO);
        }
        #[cfg(target_pointer_width = "64")]
        {
            Ok(BigInt {
                sign,
                mag: BigUint {
                    limbs: Limbs::from_trimmed_slice(trimmed),
                },
            })
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            let mag = match trimmed {
                &[v] => BigUint::from(v),
                _ => BigUint {
                    limbs: Limbs::Heap(Box::from(trimmed)),
                },
            };
            Ok(BigInt { sign, mag })
        }
    }
    #[cfg(test)]
    pub(crate) fn from_u64_slice(sign: Sign, limbs: &[u64]) -> BigInt {
        BigInt::from_biguint(sign, BigUint::from_u64_slice(limbs))
    }
    pub fn from_biguint(sign: Sign, mag: BigUint) -> BigInt {
        if sign == Sign::Zero || mag.is_zero() {
            BigInt::ZERO
        } else {
            BigInt { sign, mag }
        }
    }
    pub fn sign(&self) -> Sign {
        self.sign
    }
    pub fn magnitude(&self) -> &BigUint {
        &self.mag
    }
    pub fn is_zero(&self) -> bool {
        self.sign == Sign::Zero
    }
    pub fn bits(&self) -> u64 {
        self.mag.bits()
    }
    pub fn bit(&self, bit: u64) -> bool {
        match self.sign {
            Sign::Zero => false,
            Sign::Plus => self.mag.bit(bit),
            Sign::Minus => !self.mag.bit_sub_one(bit),
        }
    }
    pub fn iter_u32_digits(&self) -> U32Digits<'_> {
        self.mag.iter_u32_digits()
    }
    pub fn to_u64_digits(&self) -> (Sign, Vec<u64>) {
        (self.sign, self.mag.to_u64_digits())
    }
    pub fn to_u64(&self) -> Option<u64> {
        match self.sign {
            Sign::Minus => None,
            Sign::Zero => Some(0),
            Sign::Plus => self.mag.to_u64(),
        }
    }
    pub fn try_parse_bytes(buf: &[u8], radix: u32) -> Result<Option<BigInt>, BigIntOverflow> {
        let (negative, rest) = match buf.first() {
            Some(&b'-') => (true, &buf[1..]),
            Some(&b'+') => (false, &buf[1..]),
            _ => (false, buf),
        };
        if matches!(rest.first(), Some(&b'+') | Some(&b'-')) {
            return Ok(None);
        }
        let Some(mag) = BigUint::try_parse_bytes(rest, radix)? else {
            return Ok(None);
        };
        let sign = if mag.is_zero() {
            Sign::Zero
        } else if negative {
            Sign::Minus
        } else {
            Sign::Plus
        };
        Ok(Some(BigInt::from_biguint(sign, mag)))
    }
    pub fn parse_bytes(buf: &[u8], radix: u32) -> Option<BigInt> {
        Self::try_parse_bytes(buf, radix).ok().flatten()
    }
    pub fn try_to_str_radix(&self, radix: u32) -> Result<String, BigIntOverflow> {
        let magnitude = self.mag.try_to_str_radix(radix)?;
        if self.sign != Sign::Minus {
            return Ok(magnitude);
        }
        Ok(format!("-{magnitude}"))
    }
    pub fn to_str_radix(&self, radix: u32) -> String {
        self.try_to_str_radix(radix)
            .expect("BigInt formatting overflow")
    }
    #[cfg(test)]
    pub fn pow(&self, exponent: u32) -> BigInt {
        self.checked_pow(exponent).expect("BigInt overflow")
    }
    pub fn checked_pow(&self, exponent: u32) -> Result<BigInt, BigIntOverflow> {
        if exponent > 0 && !self.is_zero() {
            let lower = (self.bits() - 1).saturating_mul(u64::from(exponent)) + 1;
            check_bits(lower)?;
        }
        let mag = self.mag.checked_pow(exponent)?;
        let sign = if self.sign == Sign::Minus && exponent % 2 == 1 {
            Sign::Minus
        } else {
            Sign::Plus
        };
        Ok(BigInt::from_biguint(sign, mag))
    }
    pub fn checked_add(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        combine(self.sign, &self.mag, rhs.sign, &rhs.mag)
    }
    pub fn checked_sub(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        let sign = match rhs.sign {
            Sign::Zero => Sign::Zero,
            Sign::Plus => Sign::Minus,
            Sign::Minus => Sign::Plus,
        };
        combine(self.sign, &self.mag, sign, &rhs.mag)
    }
    pub fn checked_mul(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        Ok(BigInt::from_biguint(sign, self.mag.checked_mul(&rhs.mag)?))
    }
    #[cfg_attr(target_pointer_width = "64", inline)]
    pub fn checked_shl(&self, shift: u64) -> Result<BigInt, BigIntOverflow> {
        if self.sign == Sign::Zero || shift == 0 {
            return Ok(self.clone());
        }
        let mag = self.mag.checked_shl(shift)?;
        Ok(BigInt::from_biguint(self.sign, mag))
    }
    #[cfg_attr(target_pointer_width = "64", inline)]
    pub fn checked_shr(&self, shift: u64) -> Result<BigInt, BigIntOverflow> {
        if self.sign == Sign::Zero || shift == 0 {
            return Ok(self.clone());
        }
        let quotient = self.mag.checked_shr(shift)?;
        if self.sign == Sign::Plus {
            return Ok(BigInt::from_biguint(Sign::Plus, quotient));
        }
        let low = self.mag.with_u64_limbs(|limbs| any_low_bits(limbs, shift));
        let mag = if low {
            quotient.checked_add(&BigUint::ONE)?
        } else {
            quotient
        };
        Ok(BigInt::from_biguint(Sign::Minus, mag))
    }
    pub fn checked_not(&self) -> Result<BigInt, BigIntOverflow> {
        self.checked_not_within(MAX_BIGINT_BITS)
    }
    pub(crate) fn checked_not_within(&self, limit: u64) -> Result<BigInt, BigIntOverflow> {
        match self.sign {
            Sign::Zero => {
                check_bits_within(1, limit)?;
                Ok(BigInt::NEG_ONE)
            }
            Sign::Plus => {
                let bits = self.bits().checked_add(1).ok_or(BigIntOverflow)?;
                check_bits_within(bits, limit)?;
                let mag = self.mag.checked_add(&BigUint::ONE)?;
                Ok(BigInt::from_biguint(Sign::Minus, mag))
            }
            Sign::Minus => {
                let mag = self.mag.checked_sub(&BigUint::ONE)?;
                Ok(BigInt::from_biguint(Sign::Plus, mag))
            }
        }
    }
    pub fn checked_bitand(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        if self.sign != Sign::Minus
            && rhs.sign != Sign::Minus
            && (self.mag.to_u64().is_some() || rhs.mag.to_u64().is_some())
        {
            return Ok(BigInt::from(self.mag.low_u64() & rhs.mag.low_u64()));
        }
        self.checked_bitwise(rhs, |a, b| a & b)
    }
    pub fn checked_bitor(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        self.checked_bitwise(rhs, |a, b| a | b)
    }
    pub fn checked_bitxor(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        self.checked_bitwise(rhs, |a, b| a ^ b)
    }
    pub fn checked_bitwise(
        &self,
        rhs: &BigInt,
        op: impl Fn(u64, u64) -> u64,
    ) -> Result<BigInt, BigIntOverflow> {
        self.checked_bitwise_within(rhs, op, MAX_BIGINT_BITS)
    }
    pub(crate) fn checked_bitwise_within(
        &self,
        rhs: &BigInt,
        op: impl Fn(u64, u64) -> u64,
        limit: u64,
    ) -> Result<BigInt, BigIntOverflow> {
        if self.sign != Sign::Minus
            && rhs.sign != Sign::Minus
            && let (Some(a), Some(b)) = (self.mag.to_u64(), rhs.mag.to_u64())
        {
            let mag = BigUint::from(op(a, b));
            check_bits_within(mag.bits(), limit)?;
            return Ok(BigInt::from_biguint(Sign::Plus, mag));
        }
        let len = self.mag.limb_len().max(rhs.mag.limb_len()) + 1;
        if len <= BITWISE_STACK_LIMBS {
            let mut buf = [0u64; BITWISE_STACK_LIMBS];
            let mut x = TwosCursor::new(self);
            let mut y = TwosCursor::new(rhs);
            for slot in &mut buf[..len] {
                *slot = op(x.next_limb(), y.next_limb());
            }
            let negative = buf[len - 1] != 0;
            if negative {
                twos_negate(&mut buf[..len]);
            }
            let mag = BigUint::from_u64_slice(&buf[..len]);
            check_bits_within(mag.bits(), limit)?;
            return Ok(BigInt::from_biguint(
                if negative { Sign::Minus } else { Sign::Plus },
                mag,
            ));
        }
        let mut result = vec![0u64; len];
        let mut x = TwosCursor::new(self);
        let mut y = TwosCursor::new(rhs);
        for slot in result.iter_mut() {
            *slot = op(x.next_limb(), y.next_limb());
        }
        let negative = result[len - 1] != 0;
        if negative {
            twos_negate(&mut result);
        }
        let mag = BigUint::from_u64_vec(result);
        check_bits_within(mag.bits(), limit)?;
        Ok(BigInt::from_biguint(
            if negative { Sign::Minus } else { Sign::Plus },
            mag,
        ))
    }
    pub fn checked_div(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        if rhs.is_zero() {
            return Err(BigIntOverflow);
        }
        let (quotient, _) = self.mag.try_div_rem(&rhs.mag)?;
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        Ok(BigInt::from_biguint(sign, quotient))
    }
    pub fn checked_rem(&self, rhs: &BigInt) -> Result<BigInt, BigIntOverflow> {
        if rhs.is_zero() {
            return Err(BigIntOverflow);
        }
        let (_, remainder) = self.mag.try_div_rem(&rhs.mag)?;
        Ok(BigInt::from_biguint(self.sign, remainder))
    }
    fn from_signed(value: i128) -> BigInt {
        let mag = BigUint::from(value.unsigned_abs());
        BigInt::from_biguint(if value < 0 { Sign::Minus } else { Sign::Plus }, mag)
    }
}

impl Default for BigInt {
    fn default() -> BigInt {
        BigInt::ZERO
    }
}
impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.sign.cmp(&other.sign) {
            Ordering::Equal => match self.sign {
                Sign::Minus => other.mag.cmp(&self.mag),
                _ => self.mag.cmp(&other.mag),
            },
            order => order,
        }
    }
}
impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_str_radix(10))
    }
}
impl From<BigUint> for BigInt {
    fn from(value: BigUint) -> BigInt {
        BigInt::from_biguint(Sign::Plus, value)
    }
}
macro_rules! bigint_from_signed {
    ($($ty:ty),* $(,)?) => {
        $(impl From<$ty> for BigInt {
            fn from(value: $ty) -> BigInt { BigInt::from_signed(value as i128) }
        })*
    };
}
macro_rules! bigint_from_unsigned {
    ($($ty:ty),* $(,)?) => {
        $(impl From<$ty> for BigInt {
            fn from(value: $ty) -> BigInt { BigInt::from(BigUint::from(value)) }
        })*
    };
}
bigint_from_signed!(i8, i16, i32, i64, isize, i128);
bigint_from_unsigned!(u8, u16, u32, u64, usize, u128);

#[cfg(not(target_pointer_width = "64"))]
impl Add<&BigUint> for &BigUint {
    type Output = BigUint;
    fn add(self, rhs: &BigUint) -> BigUint {
        let limbs = match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                return BigUint::from_u128(u128::from(a) + u128::from(b));
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => add_limbs(a, b).expect("BigInt overflow"),
            (Limbs::Heap(a), _) => {
                rhs.with_u64_limbs(|b| add_limbs(a, b).expect("BigInt overflow"))
            }
            (_, Limbs::Heap(b)) => {
                self.with_u64_limbs(|a| add_limbs(a, b).expect("BigInt overflow"))
            }
        };
        BigUint::from_u64_vec(limbs)
    }
}
#[cfg(target_pointer_width = "64")]
impl Add<&BigUint> for &BigUint {
    type Output = BigUint;
    fn add(self, rhs: &BigUint) -> BigUint {
        self.checked_add(rhs).expect("BigInt overflow")
    }
}
#[cfg(not(target_pointer_width = "64"))]
impl Sub<&BigUint> for &BigUint {
    type Output = BigUint;
    fn sub(self, rhs: &BigUint) -> BigUint {
        let limbs = match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                return BigUint::from(a - b);
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => sub_limbs(a, b).expect("BigInt overflow"),
            (Limbs::Heap(a), _) => {
                rhs.with_u64_limbs(|b| sub_limbs(a, b).expect("BigInt overflow"))
            }
            (_, Limbs::Heap(b)) => {
                self.with_u64_limbs(|a| sub_limbs(a, b).expect("BigInt overflow"))
            }
        };
        BigUint::from_u64_vec(limbs)
    }
}
#[cfg(target_pointer_width = "64")]
impl Sub<&BigUint> for &BigUint {
    type Output = BigUint;
    fn sub(self, rhs: &BigUint) -> BigUint {
        self.checked_sub(rhs).expect("BigInt overflow")
    }
}
#[cfg(not(target_pointer_width = "64"))]
impl Mul<&BigUint> for &BigUint {
    type Output = BigUint;
    fn mul(self, rhs: &BigUint) -> BigUint {
        match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                let (hi, lo) = mul_wide(a, b);
                BigUint::from_u64_pair(lo, hi)
            }
            (Limbs::Inline(lo, hi), Limbs::Heap(data)) => {
                let scalar = inline_u64(*lo, *hi);
                BigUint::from_u64_vec(mul_by_u64(data, scalar).expect("BigInt overflow"))
            }
            (Limbs::Heap(data), Limbs::Inline(lo, hi)) => {
                let scalar = inline_u64(*lo, *hi);
                BigUint::from_u64_vec(mul_by_u64(data, scalar).expect("BigInt overflow"))
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => {
                if core::ptr::eq(self, rhs) {
                    if a.len() <= 10 {
                        return BigUint::from_heap_limbs(sqr_small_heap(a));
                    }
                    return BigUint::from_u64_vec(sqr_limbs(a).expect("BigInt overflow"));
                }
                if a.len() + b.len() <= 20 {
                    return BigUint::from_heap_limbs(mul_small_heap(a, b));
                }
                BigUint::from_u64_vec(mul_limbs(a, b).expect("BigInt overflow"))
            }
        }
    }
}
#[cfg(target_pointer_width = "64")]
impl Mul<&BigUint> for &BigUint {
    type Output = BigUint;
    fn mul(self, rhs: &BigUint) -> BigUint {
        self.checked_mul(rhs).expect("BigInt overflow")
    }
}
impl Div<&BigUint> for &BigUint {
    type Output = BigUint;
    fn div(self, rhs: &BigUint) -> BigUint {
        self.div_rem(rhs).0
    }
}
impl Rem<&BigUint> for &BigUint {
    type Output = BigUint;
    fn rem(self, rhs: &BigUint) -> BigUint {
        self.div_rem(rhs).1
    }
}
fn combine(
    a_sign: Sign,
    a_mag: &BigUint,
    b_sign: Sign,
    b_mag: &BigUint,
) -> Result<BigInt, BigIntOverflow> {
    if a_sign == b_sign {
        return Ok(BigInt::from_biguint(a_sign, a_mag.checked_add(b_mag)?));
    }
    match (a_sign, b_sign) {
        (Sign::Zero, _) => Ok(BigInt::from_biguint(b_sign, b_mag.clone())),
        (_, Sign::Zero) => Ok(BigInt::from_biguint(a_sign, a_mag.clone())),
        _ => match a_mag.cmp(b_mag) {
            Ordering::Equal => Ok(BigInt::ZERO),
            Ordering::Greater => Ok(BigInt::from_biguint(a_sign, a_mag.checked_sub(b_mag)?)),
            Ordering::Less => Ok(BigInt::from_biguint(b_sign, b_mag.checked_sub(a_mag)?)),
        },
    }
}
#[cfg(test)]
impl Add<&BigInt> for &BigInt {
    type Output = BigInt;
    fn add(self, rhs: &BigInt) -> BigInt {
        self.checked_add(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl Sub<&BigInt> for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: &BigInt) -> BigInt {
        self.checked_sub(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl Mul<&BigInt> for &BigInt {
    type Output = BigInt;
    fn mul(self, rhs: &BigInt) -> BigInt {
        self.checked_mul(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl Div<&BigInt> for &BigInt {
    type Output = BigInt;
    fn div(self, rhs: &BigInt) -> BigInt {
        self.checked_div(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl Rem<&BigInt> for &BigInt {
    type Output = BigInt;
    fn rem(self, rhs: &BigInt) -> BigInt {
        self.checked_rem(rhs).expect("BigInt overflow")
    }
}
macro_rules! binop_combos {
    ($trait:ident, $method:ident, $t:ty) => {
        impl $trait<&$t> for $t {
            type Output = $t;
            fn $method(self, rhs: &$t) -> $t {
                $trait::$method(&self, rhs)
            }
        }
        impl $trait<$t> for &$t {
            type Output = $t;
            fn $method(self, rhs: $t) -> $t {
                $trait::$method(self, &rhs)
            }
        }
        impl $trait<$t> for $t {
            type Output = $t;
            fn $method(self, rhs: $t) -> $t {
                $trait::$method(&self, &rhs)
            }
        }
    };
}
binop_combos!(Add, add, BigUint);
binop_combos!(Sub, sub, BigUint);
binop_combos!(Mul, mul, BigUint);
binop_combos!(Div, div, BigUint);
binop_combos!(Rem, rem, BigUint);
#[cfg(test)]
binop_combos!(Add, add, BigInt);
#[cfg(test)]
binop_combos!(Sub, sub, BigInt);
#[cfg(test)]
binop_combos!(Mul, mul, BigInt);
#[cfg(test)]
binop_combos!(Div, div, BigInt);
#[cfg(test)]
binop_combos!(Rem, rem, BigInt);
macro_rules! assign_ops {
    ($t:ty, $trait:ident, $method:ident, $op:tt) => {
        impl $trait<&$t> for $t {
            fn $method(&mut self, rhs: &$t) {
                let value = &*self $op rhs;
                *self = value;
            }
        }
        impl $trait<$t> for $t {
            fn $method(&mut self, rhs: $t) { $trait::$method(self, &rhs); }
        }
    };
}
assign_ops!(BigUint, AddAssign, add_assign, +);
assign_ops!(BigUint, SubAssign, sub_assign, -);
assign_ops!(BigUint, MulAssign, mul_assign, *);
#[cfg(test)]
assign_ops!(BigInt, AddAssign, add_assign, +);
#[cfg(test)]
assign_ops!(BigInt, SubAssign, sub_assign, -);
#[cfg(test)]
assign_ops!(BigInt, MulAssign, mul_assign, *);
impl AddAssign<u8> for BigUint {
    fn add_assign(&mut self, rhs: u8) {
        *self += BigUint::from(rhs);
    }
}
impl Neg for &BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        let sign = match self.sign {
            Sign::Minus => Sign::Plus,
            Sign::Plus => Sign::Minus,
            Sign::Zero => Sign::Zero,
        };
        BigInt {
            sign,
            mag: self.mag.clone(),
        }
    }
}
#[cfg(not(target_pointer_width = "64"))]
impl Neg for BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        -&self
    }
}
#[cfg(target_pointer_width = "64")]
impl Neg for BigInt {
    type Output = BigInt;
    fn neg(mut self) -> BigInt {
        self.sign = match self.sign {
            Sign::Minus => Sign::Plus,
            Sign::Plus => Sign::Minus,
            Sign::Zero => Sign::Zero,
        };
        self
    }
}
#[cfg(test)]
impl Not for &BigInt {
    type Output = BigInt;
    fn not(self) -> BigInt {
        self.checked_not().expect("BigInt overflow")
    }
}
#[cfg(test)]
impl Not for BigInt {
    type Output = BigInt;
    fn not(self) -> BigInt {
        !&self
    }
}
struct TwosCursor<'a> {
    mag: &'a BigUint,
    negate: bool,
    index: usize,
    carry: bool,
}
impl<'a> TwosCursor<'a> {
    fn new(value: &'a BigInt) -> Self {
        let negate = value.sign == Sign::Minus;
        TwosCursor {
            mag: &value.mag,
            negate,
            index: 0,
            carry: negate,
        }
    }
    fn next_limb(&mut self) -> u64 {
        let raw = self.mag.limb_at(self.index);
        self.index += 1;
        if !self.negate {
            return raw;
        }
        let (sum, wrapped) = (!raw).overflowing_add(u64::from(self.carry));
        self.carry = wrapped;
        sum
    }
}
fn twos_negate(limbs: &mut [u64]) {
    let mut carry = true;
    for limb in limbs.iter_mut() {
        let (sum, wrapped) = (!*limb).overflowing_add(u64::from(carry));
        *limb = sum;
        carry = wrapped;
    }
}
#[cfg(test)]
impl BitAnd<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitand(self, rhs: &BigInt) -> BigInt {
        self.checked_bitand(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl BitOr<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitor(self, rhs: &BigInt) -> BigInt {
        self.checked_bitor(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
impl BitXor<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitxor(self, rhs: &BigInt) -> BigInt {
        self.checked_bitxor(rhs).expect("BigInt overflow")
    }
}
#[cfg(test)]
binop_combos!(BitAnd, bitand, BigInt);
#[cfg(test)]
binop_combos!(BitOr, bitor, BigInt);
#[cfg(test)]
binop_combos!(BitXor, bitxor, BigInt);
macro_rules! impl_shift_ops {
    ($t:ty, $($shift:ty),* $(,)?) => {
        $(
            impl Shl<$shift> for &$t {
                type Output = $t;
                fn shl(self, rhs: $shift) -> $t {
                    self.checked_shl(rhs as u64).expect("BigInt overflow")
                }
            }
            impl Shl<$shift> for $t {
                type Output = $t;
                fn shl(self, rhs: $shift) -> $t {
                    self.checked_shl(rhs as u64).expect("BigInt overflow")
                }
            }
            impl Shr<$shift> for &$t {
                type Output = $t;
                fn shr(self, rhs: $shift) -> $t {
                    self.checked_shr(rhs as u64).expect("BigInt overflow")
                }
            }
            impl Shr<$shift> for $t {
                type Output = $t;
                fn shr(self, rhs: $shift) -> $t {
                    self.checked_shr(rhs as u64).expect("BigInt overflow")
                }
            }
        )*
    };
}
impl_shift_ops!(BigUint, u32, u64, usize);
#[cfg(test)]
impl_shift_ops!(BigInt, u32, u64, usize);
#[cfg(test)]
impl Sub<i32> for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: i32) -> BigInt {
        self - BigInt::from(rhs)
    }
}
#[cfg(test)]
impl Shl<i32> for BigInt {
    type Output = BigInt;
    fn shl(self, rhs: i32) -> BigInt {
        debug_assert!(rhs >= 0);
        self.checked_shl(rhs as u64).expect("BigInt overflow")
    }
}

#[cfg(test)]
#[path = "bigint_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "bigint/d4_tests.rs"]
mod d4_tests;
