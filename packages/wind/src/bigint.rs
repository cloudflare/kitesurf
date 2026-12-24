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
mod radix;
pub const MAX_BIGINT_BITS: u64 = (1u64 << 30) - 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BigIntOverflow;

pub(crate) fn try_vec_with_capacity(cap: usize) -> Result<Vec<u32>, BigIntOverflow> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(cap).map_err(|_| BigIntOverflow)?;
    Ok(vec)
}

pub(crate) fn try_vec_zeroed(len: usize) -> Result<Vec<u32>, BigIntOverflow> {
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
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Limbs {
    Inline([u32; 2], u8),
    Heap(Box<[u32]>),
}
impl Limbs {
    fn as_slice(&self) -> &[u32] {
        match self {
            Limbs::Inline(data, len) => &data[..usize::from(*len)],
            Limbs::Heap(data) => data,
        }
    }
    fn inline(lo: u32, hi: u32) -> Limbs {
        let len = if hi != 0 { 2 } else { u8::from(lo != 0) };
        Limbs::Inline([lo, hi], len)
    }
    fn from_vec(mut digits: Vec<u32>) -> Self {
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.len() <= 2 {
            let mut data = [0u32; 2];
            data[..digits.len()].copy_from_slice(&digits);
            Limbs::Inline(data, digits.len() as u8)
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
    pub const ZERO: BigUint = BigUint {
        limbs: Limbs::Inline([0, 0], 0),
    };
    pub const ONE: BigUint = BigUint {
        limbs: Limbs::Inline([1, 0], 1),
    };
    pub fn new(digits: Vec<u32>) -> BigUint {
        BigUint {
            limbs: Limbs::from_vec(digits),
        }
    }
    fn digits(&self) -> &[u32] {
        self.limbs.as_slice()
    }
    pub fn is_zero(&self) -> bool {
        self.digits().is_empty()
    }
    pub fn bits(&self) -> u64 {
        let digits = self.digits();
        match digits.last() {
            None => 0,
            Some(&top) => (digits.len() as u64 - 1) * 32 + u64::from(32 - top.leading_zeros()),
        }
    }
    pub fn limb_bytes(&self) -> usize {
        match &self.limbs {
            Limbs::Inline(..) => 0,
            Limbs::Heap(data) => data.len() * core::mem::size_of::<u32>(),
        }
    }
    pub fn bit(&self, bit: u64) -> bool {
        let Ok(index) = usize::try_from(bit / 32) else {
            return false;
        };
        self.digits()
            .get(index)
            .is_some_and(|&limb| (limb >> (bit % 32)) & 1 != 0)
    }
    pub fn iter_u32_digits(&self) -> core::iter::Copied<core::slice::Iter<'_, u32>> {
        self.digits().iter().copied()
    }
    pub fn to_u64_digits(&self) -> Vec<u64> {
        self.digits()
            .chunks(2)
            .map(|pair| u64::from(pair[0]) | (u64::from(pair.get(1).copied().unwrap_or(0)) << 32))
            .collect()
    }
    pub fn to_u64(&self) -> Option<u64> {
        let digits = self.digits();
        if digits.len() > 2 {
            return None;
        }
        let low = u64::from(digits.first().copied().unwrap_or(0));
        Some(low | (u64::from(digits.get(1).copied().unwrap_or(0)) << 32))
    }
    fn as_u64(&self) -> Option<u64> {
        self.to_u64()
    }
    fn from_u128(value: u128) -> BigUint {
        if let Ok(small) = u64::try_from(value) {
            return BigUint::from(small);
        }
        let limbs = [
            value as u32,
            (value >> 32) as u32,
            (value >> 64) as u32,
            (value >> 96) as u32,
        ];
        BigUint::new(limbs.to_vec())
    }
    pub fn pow(&self, exponent: u32) -> BigUint {
        self.checked_pow(exponent).expect("BigInt overflow")
    }
    pub fn checked_pow(&self, mut exponent: u32) -> Result<BigUint, BigIntOverflow> {
        let mut base = self.clone();
        let mut result = BigUint::ONE;
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = result.checked_mul(&base)?;
            }
            exponent >>= 1;
            if exponent > 0 {
                base = base.checked_mul(&base)?;
            }
        }
        Ok(result)
    }
    pub fn checked_add(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return Ok(BigUint::from_u128(u128::from(a) + u128::from(b)));
        }
        let out = BigUint::new(add_limbs(self.digits(), rhs.digits())?);
        check_bits(out.bits())?;
        Ok(out)
    }
    pub fn checked_sub(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return Ok(BigUint::from(a - b));
        }
        Ok(BigUint::new(sub_limbs(self.digits(), rhs.digits())?))
    }
    pub fn checked_mul(&self, rhs: &BigUint) -> Result<BigUint, BigIntOverflow> {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return Ok(BigUint::from_u128(u128::from(a) * u128::from(b)));
        }
        let (a, b) = (self.digits(), rhs.digits());
        let fits_by_limbs = (a.len() as u64 + b.len() as u64).saturating_mul(32) <= MAX_BIGINT_BITS;
        if !fits_by_limbs {
            check_bits((self.bits() + rhs.bits()).saturating_sub(1))?;
        }
        let limbs = match (a.len(), b.len()) {
            (1, _) => mul_by_u32(b, a[0])?,
            (_, 1) => mul_by_u32(a, b[0])?,
            _ => mul_limbs(a, b)?,
        };
        let out = BigUint::new(limbs);
        if !fits_by_limbs {
            check_bits(out.bits())?;
        }
        Ok(out)
    }
    fn shift_left(&self, shift: u64) -> BigUint {
        if shift == 0 {
            return self.clone();
        }
        if let Some(a) = self.as_u64()
            && shift < 64
        {
            return BigUint::from_u128(u128::from(a) << shift);
        }
        BigUint::new(shl_limbs(self.digits(), shift).expect("BigInt overflow"))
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
        BigUint::new(shr_limbs(self.digits(), shift))
    }
}

impl Default for BigUint {
    fn default() -> BigUint {
        BigUint::ZERO
    }
}
impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        let (a, b) = (self.digits(), other.digits());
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
impl From<u64> for BigUint {
    fn from(value: u64) -> BigUint {
        BigUint {
            limbs: Limbs::inline(value as u32, (value >> 32) as u32),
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
    pub fn iter_u32_digits(&self) -> core::iter::Copied<core::slice::Iter<'_, u32>> {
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
            return Ok(BigInt::from_biguint(
                self.sign,
                BigUint::from_u128(u128::from(a) << shift),
            ));
        }
        let limbs = shl_limbs(self.mag.digits(), shift)?;
        Ok(BigInt::from_biguint(self.sign, BigUint::new(limbs)))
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
                if any_low_bits(self.mag.digits(), shift) {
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

fn add_limbs(a: &[u32], b: &[u32]) -> Result<Vec<u32>, BigIntOverflow> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let (head, tail) = long.split_at(short.len());
    let mut out = try_vec_with_capacity(long.len() + 1)?;
    let mut carry = 0u64;
    for (&x, &y) in head.iter().zip(short) {
        let sum = u64::from(x) + u64::from(y) + carry;
        out.push(sum as u32);
        carry = sum >> 32;
    }
    for &x in tail {
        let sum = u64::from(x) + carry;
        out.push(sum as u32);
        carry = sum >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    Ok(out)
}
fn sub_limbs(a: &[u32], b: &[u32]) -> Result<Vec<u32>, BigIntOverflow> {
    let (head, tail) = a.split_at(a.len().min(b.len()));
    let mut out = try_vec_with_capacity(a.len())?;
    let mut borrow = 0i64;
    for (&x, &y) in head.iter().zip(b) {
        let diff = i64::from(x) - i64::from(y) - borrow;
        borrow = i64::from(diff < 0);
        out.push((diff + (borrow << 32)) as u32);
    }
    for &x in tail {
        let diff = i64::from(x) - borrow;
        borrow = i64::from(diff < 0);
        out.push((diff + (borrow << 32)) as u32);
    }
    assert!(borrow == 0, "attempt to subtract with overflow");
    Ok(out)
}
fn mul_by_u32(limbs: &[u32], scalar: u32) -> Result<Vec<u32>, BigIntOverflow> {
    let mut out = try_vec_with_capacity(limbs.len() + 1)?;
    let mut carry = 0u64;
    for &limb in limbs {
        let product = u64::from(limb) * u64::from(scalar) + carry;
        out.push(product as u32);
        carry = product >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    Ok(out)
}
fn mul_schoolbook(outer: &[u32], inner: &[u32]) -> Result<Vec<u32>, BigIntOverflow> {
    let mut out = try_vec_zeroed(outer.len() + inner.len())?;
    for (i, &x) in outer.iter().enumerate() {
        if x == 0 {
            continue;
        }
        let k = u64::from(x);
        let (head, rest) = out.split_at_mut(i + inner.len());
        let dst = &mut head[i..];
        let mut carry = 0u64;
        for (slot, &y) in dst.iter_mut().zip(inner) {
            let product = k * u64::from(y) + u64::from(*slot) + carry;
            *slot = product as u32;
            carry = product >> 32;
        }
        if let Some(slot) = rest.first_mut() {
            *slot = carry as u32;
        }
    }
    Ok(out)
}
fn add_into(out: &mut [u32], src: &[u32], offset: usize) {
    let mut carry = 0u64;
    for (i, &limb) in src.iter().enumerate() {
        let Some(slot) = out.get_mut(offset + i) else {
            return;
        };
        let sum = u64::from(*slot) + u64::from(limb) + carry;
        *slot = sum as u32;
        carry = sum >> 32;
    }
    let mut index = offset + src.len();
    while carry != 0 {
        let Some(slot) = out.get_mut(index) else {
            return;
        };
        let sum = u64::from(*slot) + carry;
        *slot = sum as u32;
        carry = sum >> 32;
        index += 1;
    }
}
fn karatsuba(a: &[u32], b: &[u32]) -> Result<Vec<u32>, BigIntOverflow> {
    let half = a.len().max(b.len()).div_ceil(2);
    let (a0, a1) = a.split_at(half.min(a.len()));
    let (b0, b1) = b.split_at(half.min(b.len()));
    let z0 = mul_limbs(a0, b0)?;
    let z2 = mul_limbs(a1, b1)?;
    let z1 = mul_limbs(&add_limbs(a0, a1)?, &add_limbs(b0, b1)?)?;
    let z1 = sub_limbs(&sub_limbs(&z1, &z0)?, &z2)?;
    let mut out = try_vec_zeroed(a.len() + b.len())?;
    add_into(&mut out, &z0, 0);
    add_into(&mut out, &z1, half);
    add_into(&mut out, &z2, 2 * half);
    Ok(out)
}
fn mul_limbs(a: &[u32], b: &[u32]) -> Result<Vec<u32>, BigIntOverflow> {
    if a.is_empty() || b.is_empty() {
        return Ok(Vec::new());
    }
    if a.len() >= 32 && b.len() >= 32 {
        return karatsuba(a, b);
    }
    let (outer, inner) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    mul_schoolbook(outer, inner)
}
fn shl_limbs(limbs: &[u32], shift: u64) -> Result<Vec<u32>, BigIntOverflow> {
    if limbs.is_empty() {
        return Ok(Vec::new());
    }
    let word_shift = (shift / 32) as usize;
    let bit_shift = (shift % 32) as u32;
    let mut out = try_vec_zeroed(word_shift + limbs.len() + usize::from(bit_shift != 0))?;
    if bit_shift == 0 {
        out[word_shift..word_shift + limbs.len()].copy_from_slice(limbs);
        return Ok(out);
    }
    let mut carry = 0u32;
    for (i, &limb) in limbs.iter().enumerate() {
        out[word_shift + i] = (limb << bit_shift) | carry;
        carry = limb >> (32 - bit_shift);
    }
    out[word_shift + limbs.len()] = carry;
    Ok(out)
}
fn shr_limbs(limbs: &[u32], shift: u64) -> Vec<u32> {
    let word_shift = shift / 32;
    if word_shift >= limbs.len() as u64 {
        return Vec::new();
    }
    let word_shift = word_shift as usize;
    let bit_shift = (shift % 32) as u32;
    let src = &limbs[word_shift..];
    if bit_shift == 0 {
        return src.to_vec();
    }
    let mut out = Vec::with_capacity(src.len());
    for (i, &limb) in src.iter().enumerate() {
        let high = src.get(i + 1).map_or(0, |&next| next << (32 - bit_shift));
        out.push((limb >> bit_shift) | high);
    }
    out
}
fn any_low_bits(limbs: &[u32], shift: u64) -> bool {
    if shift == 0 {
        return false;
    }
    let full_words = shift / 32;
    if full_words >= limbs.len() as u64 {
        return limbs.iter().any(|&limb| limb != 0);
    }
    let full_words = full_words as usize;
    if limbs[..full_words].iter().any(|&limb| limb != 0) {
        return true;
    }
    let bits = (shift % 32) as u32;
    bits != 0 && (limbs[full_words] & ((1u32 << bits) - 1)) != 0
}

impl Add<&BigUint> for &BigUint {
    type Output = BigUint;
    fn add(self, rhs: &BigUint) -> BigUint {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return BigUint::from_u128(u128::from(a) + u128::from(b));
        }
        BigUint::new(add_limbs(self.digits(), rhs.digits()).expect("BigInt overflow"))
    }
}
impl Sub<&BigUint> for &BigUint {
    type Output = BigUint;
    fn sub(self, rhs: &BigUint) -> BigUint {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return BigUint::from(a - b);
        }
        BigUint::new(sub_limbs(self.digits(), rhs.digits()).expect("BigInt overflow"))
    }
}
impl Mul<&BigUint> for &BigUint {
    type Output = BigUint;
    fn mul(self, rhs: &BigUint) -> BigUint {
        if let (Some(a), Some(b)) = (self.as_u64(), rhs.as_u64()) {
            return BigUint::from_u128(u128::from(a) * u128::from(b));
        }
        let (a, b) = (self.digits(), rhs.digits());
        if a.len() == 1 {
            return BigUint::new(mul_by_u32(b, a[0]).expect("BigInt overflow"));
        }
        if b.len() == 1 {
            return BigUint::new(mul_by_u32(a, b[0]).expect("BigInt overflow"));
        }
        BigUint::new(mul_limbs(a, b).expect("BigInt overflow"))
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
fn twos_limbs(value: &BigInt, len: usize) -> Vec<u32> {
    let mut out = vec![0u32; len];
    match value.sign {
        Sign::Minus => {
            let reduced = &value.mag - &BigUint::ONE;
            let digits = reduced.digits();
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = !digits.get(i).copied().unwrap_or(0);
            }
        }
        _ => {
            let digits = value.mag.digits();
            out[..digits.len()].copy_from_slice(digits);
        }
    }
    out
}
fn bitwise(x: &BigInt, y: &BigInt, op: impl Fn(u32, u32) -> u32) -> BigInt {
    if x.sign != Sign::Minus
        && y.sign != Sign::Minus
        && let (Some(a), Some(b)) = (x.mag.as_u64(), y.mag.as_u64())
    {
        let lo = op(a as u32, b as u32);
        let hi = op((a >> 32) as u32, (b >> 32) as u32);
        let mag = BigUint {
            limbs: Limbs::inline(lo, hi),
        };
        return BigInt::from_biguint(Sign::Plus, mag);
    }
    let len = x.mag.digits().len().max(y.mag.digits().len()) + 1;
    let a = twos_limbs(x, len);
    let b = twos_limbs(y, len);
    let mut result: Vec<u32> = a.iter().zip(b.iter()).map(|(&l, &r)| op(l, r)).collect();
    if result[len - 1] == 0 {
        return BigInt::from_biguint(Sign::Plus, BigUint::new(result));
    }
    for limb in result.iter_mut() {
        *limb = !*limb;
    }
    let mut carry = 1u64;
    for limb in result.iter_mut() {
        let sum = u64::from(*limb) + carry;
        *limb = sum as u32;
        carry = sum >> 32;
    }
    BigInt::from_biguint(Sign::Minus, BigUint::new(result))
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
