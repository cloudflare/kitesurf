// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimal signed and unsigned arbitrary-precision integers.

use core::cmp::Ordering;
use core::fmt;
use core::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Rem, Shl, Shr, Sub, SubAssign};
#[cfg(test)]
use core::ops::{BitAnd, BitOr, BitXor, Not};
mod radix;
pub const MAX_BIGINT_BITS: u64 = (1u64 << 30) - 64;
const BITWISE_STACK_LIMBS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BigIntOverflow;

    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).map_err(|_| BigIntOverflow)?;
    Ok(vec)
}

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
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Limbs {
}
impl Limbs {
        while digits.last() == Some(&0) {
            digits.pop();
        }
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
    };
    pub const ONE: BigUint = BigUint {
    };
    pub fn new(digits: Vec<u32>) -> BigUint {
        BigUint {
            limbs: Limbs::from_vec(digits),
        }
    }
    pub(crate) fn try_from_u64_slice(limbs: &[u64]) -> Result<BigUint, BigIntOverflow> {
            [] => Ok(BigUint::ZERO),
            &[v] => Ok(BigUint::from(v)),
            trimmed => Ok(BigUint {
            }),
    pub(crate) fn from_u64_slice(limbs: &[u64]) -> BigUint {
        BigUint::try_from_u64_slice(limbs).expect("BigInt overflow")
    }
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
    }
    pub fn is_zero(&self) -> bool {
    }
    pub fn bits(&self) -> u64 {
            None => 0,
    }
    pub fn limb_bytes(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(..) => 0,
        }
    }
    pub fn bit(&self, bit: u64) -> bool {
            return false;
        };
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
    }
    pub fn to_u64_digits(&self) -> Vec<u64> {
    }
    pub fn to_u64(&self) -> Option<u64> {
        }
    }
    fn as_u64(&self) -> Option<u64> {
        self.to_u64()
    }
    fn from_u128(value: u128) -> BigUint {
        if let Ok(small) = u64::try_from(value) {
            return BigUint::from(small);
        }
    }
    pub fn pow(&self, exponent: u32) -> BigUint {
        self.checked_pow(exponent).expect("BigInt overflow")
    }
    pub fn checked_pow(&self, mut exponent: u32) -> Result<BigUint, BigIntOverflow> {
        let mut base = self.clone();
        let mut result = BigUint::ONE;
        while exponent > 0 {
            if exponent & 1 == 1 {
            }
            exponent >>= 1;
            if exponent > 0 {
            }
        }
        Ok(result)
    }
    pub fn checked_add(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        check_bits(out.bits())?;
        Ok(out)
    }
    pub fn checked_sub(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
                if a < b {
                    return Err(BigIntOverflow);
                }
    }
        if !fits_by_limbs {
        }
        if !fits_by_limbs {
            check_bits(out.bits())?;
        }
        Ok(out)
    }
    pub fn checked_shl(&self, shift: u64) -> Result<BigUint, BigIntOverflow> {
        if shift == 0 || self.is_zero() {
            return Ok(self.clone());
        }
        check_bits(self.bits().checked_add(shift).ok_or(BigIntOverflow)?)?;
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            return Ok(BigUint::from_u64_pair(lo, hi));
        }
        let limbs = self.with_u64_limbs(|limbs| shl_limbs(limbs, shift))?;
        Ok(BigUint::from_u64_vec(limbs))
    }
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
}

impl Default for BigUint {
    fn default() -> BigUint {
        BigUint::ZERO
    }
}
impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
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
    pub(crate) fn try_from_u64_slice(sign: Sign, limbs: &[u64]) -> Result<BigInt, BigIntOverflow> {
        Ok(BigInt::from_biguint(
            sign,
            BigUint::try_from_u64_slice(limbs)?,
        ))
    }
    #[cfg(test)]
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
    pub fn checked_shl(&self, shift: u64) -> Result<BigInt, BigIntOverflow> {
        if self.sign == Sign::Zero || shift == 0 {
            return Ok(self.clone());
        }
        let mag = self.mag.checked_shl(shift)?;
        Ok(BigInt::from_biguint(self.sign, mag))
    }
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

impl Add<&BigUint> for &BigUint {
    type Output = BigUint;
    fn add(self, rhs: &BigUint) -> BigUint {
    }
}
impl Sub<&BigUint> for &BigUint {
    type Output = BigUint;
    fn sub(self, rhs: &BigUint) -> BigUint {
    }
}
impl Mul<&BigUint> for &BigUint {
    type Output = BigUint;
    fn mul(self, rhs: &BigUint) -> BigUint {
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
impl Neg for BigInt {
    type Output = BigInt;
    fn neg(self) -> BigInt {
        -&self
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
    for limb in limbs.iter_mut() {
        let (sum, wrapped) = (!*limb).overflowing_add(u64::from(carry));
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
