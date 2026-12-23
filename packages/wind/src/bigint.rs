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
/// The sign of a [`BigInt`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Sign {
    Minus,
    NoSign,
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
    pub fn pow(&self, mut exponent: u32) -> BigUint {
        let mut base = self.clone();
        let mut result = BigUint::ONE;
        while exponent > 0 {
            if exponent & 1 == 1 {
                result = &result * &base;
            }
            exponent >>= 1;
            if exponent > 0 {
                base = &base * &base;
            }
        }
        result
    }
    fn shift_left(&self, shift: u64) -> BigUint {
        BigUint::new(shl_limbs(self.digits(), shift))
    }
    fn shift_right(&self, shift: u64) -> BigUint {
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
        BigUint::new(vec![value as u32, (value >> 32) as u32])
    }
}
impl From<u128> for BigUint {
    fn from(value: u128) -> BigUint {
        let limbs = [
            value as u32,
            (value >> 32) as u32,
            (value >> 64) as u32,
            (value >> 96) as u32,
        ];
        BigUint::new(limbs.to_vec())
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
        sign: Sign::NoSign,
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
        if sign == Sign::NoSign || mag.is_zero() {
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
        self.sign == Sign::NoSign
    }
    pub fn bits(&self) -> u64 {
        self.mag.bits()
    }
    pub fn bit(&self, bit: u64) -> bool {
        match self.sign {
            Sign::NoSign => false,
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
            Sign::NoSign => Some(0),
            Sign::Plus => self.mag.to_u64(),
        }
    }
    pub fn parse_bytes(buf: &[u8], radix: u32) -> Option<BigInt> {
        let (negative, rest) = match buf.first() {
            Some(&b'-') => (true, &buf[1..]),
            Some(&b'+') => (false, &buf[1..]),
            _ => (false, buf),
        };
        if matches!(rest.first(), Some(&b'+') | Some(&b'-')) {
            return None;
        }
        let mag = BigUint::parse_bytes(rest, radix)?;
        let sign = if mag.is_zero() {
            Sign::NoSign
        } else if negative {
            Sign::Minus
        } else {
            Sign::Plus
        };
        Some(BigInt::from_biguint(sign, mag))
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
        let mag = self.mag.pow(exponent);
        let sign = if self.sign == Sign::Minus && exponent % 2 == 1 {
            Sign::Minus
        } else {
            Sign::Plus
        };
        BigInt::from_biguint(sign, mag)
    }
    fn shift_left(&self, shift: u64) -> BigInt {
        if self.sign == Sign::NoSign {
            return BigInt::ZERO;
        }
        BigInt::from_biguint(self.sign, BigUint::new(shl_limbs(self.mag.digits(), shift)))
    }
    fn shift_right(&self, shift: u64) -> BigInt {
        match self.sign {
            Sign::NoSign => BigInt::ZERO,
            Sign::Plus => BigInt::from_biguint(
                Sign::Plus,
                BigUint::new(shr_limbs(self.mag.digits(), shift)),
            ),
            Sign::Minus => {
                let mut quotient = BigUint::new(shr_limbs(self.mag.digits(), shift));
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

fn add_limbs(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (i, &limb) in long.iter().enumerate() {
        let sum = u64::from(limb) + u64::from(short.get(i).copied().unwrap_or(0)) + carry;
        out.push(sum as u32);
        carry = sum >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}
fn sub_limbs(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, &limb) in a.iter().enumerate() {
        let diff = i64::from(limb) - i64::from(b.get(i).copied().unwrap_or(0)) - borrow;
        if diff < 0 {
            out.push((diff + (1i64 << 32)) as u32);
            borrow = 1;
        } else {
            out.push(diff as u32);
            borrow = 0;
        }
    }
    assert!(borrow == 0, "attempt to subtract with overflow");
    out
}
fn mul_limbs(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let product = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = product as u32;
            carry = product >> 32;
        }
        out[i + b.len()] = carry as u32;
    }
    out
}
fn shl_limbs(limbs: &[u32], shift: u64) -> Vec<u32> {
    if limbs.is_empty() {
        return Vec::new();
    }
    let word_shift = (shift / 32) as usize;
    let bit_shift = (shift % 32) as u32;
    let mut out = vec![0u32; word_shift + limbs.len() + usize::from(bit_shift != 0)];
    if bit_shift == 0 {
        out[word_shift..word_shift + limbs.len()].copy_from_slice(limbs);
        return out;
    }
    let mut carry = 0u32;
    for (i, &limb) in limbs.iter().enumerate() {
        out[word_shift + i] = (limb << bit_shift) | carry;
        carry = limb >> (32 - bit_shift);
    }
    out[word_shift + limbs.len()] = carry;
    out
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
        BigUint::new(add_limbs(self.digits(), rhs.digits()))
    }
}
impl Sub<&BigUint> for &BigUint {
    type Output = BigUint;
    fn sub(self, rhs: &BigUint) -> BigUint {
        BigUint::new(sub_limbs(self.digits(), rhs.digits()))
    }
}
impl Mul<&BigUint> for &BigUint {
    type Output = BigUint;
    fn mul(self, rhs: &BigUint) -> BigUint {
        BigUint::new(mul_limbs(self.digits(), rhs.digits()))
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
impl Add<&BigInt> for &BigInt {
    type Output = BigInt;
    fn add(self, rhs: &BigInt) -> BigInt {
        match (self.sign, rhs.sign) {
            (Sign::NoSign, _) => rhs.clone(),
            (_, Sign::NoSign) => self.clone(),
            (Sign::Plus, Sign::Plus) => BigInt::from_biguint(Sign::Plus, &self.mag + &rhs.mag),
            (Sign::Minus, Sign::Minus) => BigInt::from_biguint(Sign::Minus, &self.mag + &rhs.mag),
            _ => add_opposite(self, rhs),
        }
    }
}
fn add_opposite(a: &BigInt, b: &BigInt) -> BigInt {
    match a.mag.cmp(&b.mag) {
        Ordering::Equal => BigInt::ZERO,
        Ordering::Greater => BigInt::from_biguint(a.sign, &a.mag - &b.mag),
        Ordering::Less => BigInt::from_biguint(b.sign, &b.mag - &a.mag),
    }
}
impl Sub<&BigInt> for &BigInt {
    type Output = BigInt;
    fn sub(self, rhs: &BigInt) -> BigInt {
        self + &(-rhs)
    }
}
impl Mul<&BigInt> for &BigInt {
    type Output = BigInt;
    fn mul(self, rhs: &BigInt) -> BigInt {
        let sign = if self.sign == rhs.sign {
            Sign::Plus
        } else {
            Sign::Minus
        };
        BigInt::from_biguint(sign, &self.mag * &rhs.mag)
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
            Sign::NoSign => Sign::NoSign,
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
            Sign::NoSign => BigInt::NEG_ONE,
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
