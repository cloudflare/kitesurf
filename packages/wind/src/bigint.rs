// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal signed and unsigned arbitrary-precision integers.

use core::cmp::Ordering;
use core::fmt;
use core::ops::{
    Add, AddAssign, BitAnd, BitOr, BitXor, Div, Mul, MulAssign, Neg, Not, Rem, Shl, Shr, Sub,
    SubAssign,
};
mod arith;
mod radix;
pub(crate) mod small;
#[cfg(test)]
mod small_tests;
pub(crate) use arith::{mul_schoolbook_into, mul_wide, sqr_schoolbook_into, trim_slice};
pub use arith::U32Digits;
use arith::{
    add_limbs, any_low_bits, mul_by_u64, mul_limbs, mul_small_heap, shl_limbs, shr_limbs,
    sqr_limbs, sqr_small_heap, sub_limbs,
};
#[cfg(test)]
use arith::mul_schoolbook;
pub const MAX_BIGINT_BITS: u64 = (1u64 << 30) - 64;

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

pub(crate) fn check_bits(bits: u64) -> Result<(), BigIntOverflow> {
    (bits <= MAX_BIGINT_BITS)
        .then_some(())
        .ok_or(BigIntOverflow)
}

/// The sign of a [`BigInt`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Sign {
    Minus,
    Zero,
    Plus,
}
#[inline(always)]
const fn inline_u64(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Limbs {
    Inline(u32, u32),
    Heap(Box<[u64]>),
}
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

/// An unsigned arbitrary-precision integer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigUint {
    limbs: Limbs,
}

impl BigUint {
    pub const ZERO: BigUint = BigUint {
        limbs: Limbs::Inline(0, 0),
    };
    pub const ONE: BigUint = BigUint {
        limbs: Limbs::Inline(1, 0),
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
    fn from_u64_pair(lo: u64, hi: u64) -> BigUint {
        if hi == 0 {
            BigUint::from(lo)
        } else {
            BigUint {
                limbs: Limbs::Heap(Box::new([lo, hi])),
            }
        }
    }
    fn from_heap_limbs(limbs: Box<[u64]>) -> BigUint {
        BigUint {
            limbs: Limbs::Heap(limbs),
        }
    }
    pub(crate) fn from_u64_slice(limbs: &[u64]) -> BigUint {
        match arith::trim_slice(limbs) {
            [] => BigUint::ZERO,
            &[v] => BigUint::from(v),
            trimmed => BigUint {
                limbs: Limbs::Heap(Box::from(trimmed)),
            },
        }
    }
    pub(crate) fn heap_limbs(&self) -> Option<&[u64]> {
        match &self.limbs {
            Limbs::Inline(..) => None,
            Limbs::Heap(data) => Some(data),
        }
    }
    pub(crate) fn low_u64(&self) -> u64 {
        match &self.limbs {
            Limbs::Inline(lo, hi) => inline_u64(*lo, *hi),
            Limbs::Heap(data) => data[0],
        }
    }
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
    pub(super) fn limb_len(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(0, 0) => 0,
            Limbs::Inline(..) => 1,
            Limbs::Heap(data) => data.len(),
        }
    }
    pub fn is_zero(&self) -> bool {
        matches!(self.limbs, Limbs::Inline(0, 0))
    }
    pub fn bits(&self) -> u64 {
        self.with_u64_limbs(|digits| match digits.last() {
            None => 0,
            Some(&top) => (digits.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros()),
        })
    }
    pub fn limb_bytes(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(..) => 0,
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
    pub fn iter_u32_digits(&self) -> U32Digits<'_> {
        match &self.limbs {
            Limbs::Inline(lo, hi) => U32Digits::from_inline(*lo, *hi),
            Limbs::Heap(data) => U32Digits::from_heap(data),
        }
    }
    pub fn to_u64_digits(&self) -> Vec<u64> {
        self.with_u64_limbs(<[u64]>::to_vec)
    }
    pub fn to_u64(&self) -> Option<u64> {
        match &self.limbs {
            Limbs::Inline(lo, hi) => Some(inline_u64(*lo, *hi)),
            Limbs::Heap(_) => None,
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
    pub fn checked_sub(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        let limbs = match (&self.limbs, &rhs.limbs) {
            (Limbs::Inline(alo, ahi), Limbs::Inline(blo, bhi)) => {
                let a = inline_u64(*alo, *ahi);
                let b = inline_u64(*blo, *bhi);
                return Ok(BigUint::from(a - b));
            }
            (Limbs::Heap(a), Limbs::Heap(b)) => sub_limbs(a, b)?,
            (Limbs::Heap(a), _) => rhs.with_u64_limbs(|b| sub_limbs(a, b))?,
            (_, Limbs::Heap(b)) => self.with_u64_limbs(|a| sub_limbs(a, b))?,
        };
        Ok(BigUint::from_u64_vec(limbs))
    }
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
    fn shift_left(&self, shift: u64) -> BigUint {
        if shift == 0 {
            return self.clone();
        }
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            let lo = a << shift;
            let hi = a >> (64 - shift);
            return BigUint::from_u64_pair(lo, hi);
        }
        let limbs = self.with_u64_limbs(|limbs| shl_limbs(limbs, shift).expect("BigInt overflow"));
        BigUint::from_u64_vec(limbs)
    }
    fn shift_right(&self, shift: u64) -> BigUint {
        if shift == 0 {
            return self.clone();
        }
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            return BigUint::from(a >> shift);
        }
        BigUint::from_u64_vec(self.with_u64_limbs(|limbs| shr_limbs(limbs, shift)))
    }
}

impl Default for BigUint {
    fn default() -> BigUint {
        BigUint::ZERO
    }
}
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
impl From<u64> for BigUint {
    fn from(value: u64) -> BigUint {
        BigUint {
            limbs: Limbs::Inline(value as u32, (value >> 32) as u32),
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
#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<BigInt>>() == 16);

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
            Sign::Minus => !(&self.mag - &BigUint::ONE).bit(bit),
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
    pub fn to_str_radix(&self, radix: u32) -> String {
        let magnitude = self.mag.to_str_radix(radix);
        if self.sign == Sign::Minus {
            format!("-{magnitude}")
        } else {
            magnitude
        }
    }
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
    pub fn checked_shl(&self, shift: u64) -> Result<BigInt, BigIntOverflow> {
        if self.sign == Sign::Zero || shift == 0 {
            return Ok(self.clone());
        }
        check_bits(self.bits().checked_add(shift).ok_or(BigIntOverflow)?)?;
        if let (Some(a), true) = (self.mag.as_u64(), shift < 64) {
            let lo = a << shift;
            let hi = a >> (64 - shift);
            let mag = BigUint::from_u64_pair(lo, hi);
            return Ok(BigInt::from_biguint(self.sign, mag));
        }
        let limbs = self.mag.with_u64_limbs(|limbs| shl_limbs(limbs, shift))?;
        Ok(BigInt::from_biguint(
            self.sign,
            BigUint::from_u64_vec(limbs),
        ))
    }
    fn shift_left(&self, shift: u64) -> BigInt {
        if self.sign == Sign::Zero {
            return BigInt::ZERO;
        }
        BigInt::from_biguint(self.sign, self.mag.shift_left(shift))
    }
    fn shift_right(&self, shift: u64) -> BigInt {
        let quotient = self.mag.shift_right(shift);
        match self.sign {
            Sign::Zero => BigInt::ZERO,
            Sign::Plus => BigInt::from_biguint(Sign::Plus, quotient),
            Sign::Minus => {
                let mut quotient = quotient;
                let low = self.mag.with_u64_limbs(|limbs| any_low_bits(limbs, shift));
                if low {
                    quotient += 1u8;
                }
                BigInt::from_biguint(Sign::Minus, quotient)
            }
        }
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
impl Add<&BigInt> for &BigInt {
    type Output = BigInt;
    fn add(self, rhs: &BigInt) -> BigInt {
        self.checked_add(rhs).expect("BigInt overflow")
    }
}
impl Sub<&BigInt> for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: &BigInt) -> BigInt {
        self.checked_sub(rhs).expect("BigInt overflow")
    }
}
impl Mul<&BigInt> for &BigInt {
    type Output = BigInt;
    fn mul(self, rhs: &BigInt) -> BigInt {
        self.checked_mul(rhs).expect("BigInt overflow")
    }
}
impl Div<&BigInt> for &BigInt {
    type Output = BigInt;
    fn div(self, rhs: &BigInt) -> BigInt {
        let (quotient, _) = self.mag.div_rem(&rhs.mag);
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        BigInt::from_biguint(sign, quotient)
    }
}
impl Rem<&BigInt> for &BigInt {
    type Output = BigInt;
    fn rem(self, rhs: &BigInt) -> BigInt {
        let (_, remainder) = self.mag.div_rem(&rhs.mag);
        BigInt::from_biguint(self.sign, remainder)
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
binop_combos!(Add, add, BigInt);
binop_combos!(Sub, sub, BigInt);
binop_combos!(Mul, mul, BigInt);
binop_combos!(Div, div, BigInt);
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
assign_ops!(BigInt, AddAssign, add_assign, +);
assign_ops!(BigInt, SubAssign, sub_assign, -);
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
impl Neg for BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        -&self
    }
}
impl Not for &BigInt {
    type Output = BigInt;
    fn not(self) -> BigInt {
        match self.sign {
            Sign::Zero => BigInt::NEG_ONE,
            Sign::Plus => BigInt::from_biguint(Sign::Minus, &self.mag + &BigUint::ONE),
            Sign::Minus => BigInt::from_biguint(Sign::Plus, &self.mag - &BigUint::ONE),
        }
    }
}
impl Not for BigInt {
    type Output = BigInt;
    fn not(self) -> BigInt {
        !&self
    }
}
fn twos_limbs(value: &BigInt, len: usize) -> Vec<u64> {
    let mut out = vec![0u64; len];
    match value.sign {
        Sign::Minus => {
            let reduced = &value.mag - &BigUint::ONE;
            reduced.with_u64_limbs(|digits| {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = !digits.get(i).copied().unwrap_or(0);
                }
            });
        }
        _ => {
            value.mag.with_u64_limbs(|digits| {
                out[..digits.len()].copy_from_slice(digits);
            });
        }
    }
    out
}
fn bitwise(x: &BigInt, y: &BigInt, op: impl Fn(u64, u64) -> u64) -> BigInt {
    if x.sign != Sign::Minus
        && y.sign != Sign::Minus
        && let (Some(a), Some(b)) = (x.mag.as_u64(), y.mag.as_u64())
    {
        let mag = BigUint::from(op(a, b));
        return BigInt::from_biguint(Sign::Plus, mag);
    }
    let len = x.mag.limb_len().max(y.mag.limb_len()) + 1;
    let a = twos_limbs(x, len);
    let b = twos_limbs(y, len);
    let mut result: Vec<u64> = a.iter().zip(b.iter()).map(|(&l, &r)| op(l, r)).collect();
    if result[len - 1] == 0 {
        return BigInt::from_biguint(Sign::Plus, BigUint::from_u64_vec(result));
    }
    for limb in result.iter_mut() {
        *limb = !*limb;
    }
    let mut carry = true;
    for limb in result.iter_mut() {
        let (sum, wrapped) = limb.overflowing_add(u64::from(carry));
        *limb = sum;
        carry = wrapped;
    }
    BigInt::from_biguint(Sign::Minus, BigUint::from_u64_vec(result))
}
impl BitAnd<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitand(self, rhs: &BigInt) -> BigInt {
        bitwise(self, rhs, |a, b| a & b)
    }
}
impl BitOr<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitor(self, rhs: &BigInt) -> BigInt {
        bitwise(self, rhs, |a, b| a | b)
    }
}
impl BitXor<&BigInt> for &BigInt {
    type Output = BigInt;
    fn bitxor(self, rhs: &BigInt) -> BigInt {
        bitwise(self, rhs, |a, b| a ^ b)
    }
}
binop_combos!(BitAnd, bitand, BigInt);
binop_combos!(BitOr, bitor, BigInt);
binop_combos!(BitXor, bitxor, BigInt);
macro_rules! impl_shift_ops {
    ($t:ty, $($shift:ty),* $(,)?) => {
        $(
            impl Shl<$shift> for &$t {
                type Output = $t;
                fn shl(self, rhs: $shift) -> $t { self.shift_left(rhs as u64) }
            }
            impl Shl<$shift> for $t {
                type Output = $t;
                fn shl(self, rhs: $shift) -> $t { self.shift_left(rhs as u64) }
            }
            impl Shr<$shift> for &$t {
                type Output = $t;
                fn shr(self, rhs: $shift) -> $t { self.shift_right(rhs as u64) }
            }
            impl Shr<$shift> for $t {
                type Output = $t;
                fn shr(self, rhs: $shift) -> $t { self.shift_right(rhs as u64) }
            }
        )*
    };
}
impl_shift_ops!(BigUint, u32, u64, usize);
impl_shift_ops!(BigInt, u32, u64, usize);
impl Sub<i32> for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: i32) -> BigInt {
        self - BigInt::from(rhs)
    }
}
impl Shl<i32> for BigInt {
    type Output = BigInt;
    fn shl(self, rhs: i32) -> BigInt {
        debug_assert!(rhs >= 0);
        self.shift_left(rhs as u64)
    }
}

#[cfg(test)]
#[path = "bigint_tests.rs"]
mod tests;
