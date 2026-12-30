// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Radix parsing, formatting, and division helpers.

use alloc::vec;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{BigIntOverflow, BigUint, MAX_BIGINT_BITS, check_bits};
use crate::string::MAX_STRING_UNITS;

impl BigUint {
    pub fn try_parse_bytes(buf: &[u8], radix: u32) -> Result<Option<BigUint>, BigIntOverflow> {
        if !(2..=36).contains(&radix) {
            return Ok(None);
        }
        let mut bytes = buf;
        if bytes.first() == Some(&b'+') && bytes.get(1) != Some(&b'+') {
            bytes = &bytes[1..];
        }
        if bytes.is_empty() || bytes[0] == b'_' {
            return Ok(None);
        }
        let value = if radix == 10 {
            parse_decimal(bytes)?
        } else {
            parse_radix_digits(bytes, radix)?.map(BigUint::from_u64_vec)
        };
        let Some(value) = value else {
            return Ok(None);
        };
        if value.bits() > MAX_BIGINT_BITS {
            return Err(BigIntOverflow);
        }
        Ok(Some(value))
    }
    pub fn parse_bytes(buf: &[u8], radix: u32) -> Option<BigUint> {
        Self::try_parse_bytes(buf, radix).ok().flatten()
    }
    pub fn try_to_str_radix(&self, radix: u32) -> Result<String, BigIntOverflow> {
        assert!((2..=36).contains(&radix), "radix must be in 2..=36");
        if self.is_zero() {
            return Ok("0".to_owned());
        }
        let digits = radix_digits_bound(self.bits(), radix);
        if digits > u64::from(MAX_STRING_UNITS) {
            return Err(BigIntOverflow);
        }
        if radix.is_power_of_two() {
            Ok(self.to_str_pow2(radix))
        } else if radix == 10 {
            Ok(self.to_str_decimal())
        } else {
            Ok(self.to_str_general(radix))
        }
    }
    pub fn to_str_radix(&self, radix: u32) -> String {
        self.try_to_str_radix(radix)
            .expect("BigInt formatting overflow")
    }
    fn to_str_pow2(&self, radix: u32) -> String {
        let bits = u64::from(radix.trailing_zeros());
        let mut remaining = self.bits();
        let mut take = match remaining % bits {
            0 => bits,
            rest => rest,
        };
        let mut out = String::new();
        while remaining > 0 {
            let start = remaining - take;
            out.push(char::from(digit_char(self.bits_at(start, take as u32))));
            remaining = start;
            take = bits;
        }
        out
    }
    fn bits_at(&self, start: u64, count: u32) -> u32 {
        let index = (start / 64) as usize;
        let offset = (start % 64) as u32;
        self.with_u64_limbs(|digits| {
            let low = digits.get(index).copied().unwrap_or(0) >> offset;
            let high = if offset + count > 64 {
                digits.get(index + 1).copied().unwrap_or(0) << (64 - offset)
            } else {
                0
            };
            ((low | high) & ((1u64 << count) - 1)) as u32
        })
    }
    fn to_str_general(&self, radix: u32) -> String {
        let mut chunk_base = 1u32;
        let mut chunk_digits = 0u32;
        while let Some(next) = chunk_base.checked_mul(radix) {
            chunk_base = next;
            chunk_digits += 1;
        }
        self.to_str_chunks(radix, chunk_base, chunk_digits)
    }
    fn to_str_decimal(&self) -> String {
        if let Some(value) = self.as_u64() {
            return value.to_string();
        }
        self.to_str_chunks(10, 1_000_000_000, 9)
    }
    #[inline(always)]
    fn to_str_chunks(&self, radix: u32, chunk_base: u32, chunk_digits: u32) -> String {
        let mut digits = self.to_u64_digits();
        let mut chunks = Vec::new();
        let divisor = u64::from(chunk_base);
        while !digits.is_empty() {
            let mut rem = 0u64;
            for limb in digits.iter_mut().rev() {
                let hi_part = *limb >> 32;
                let lo_part = *limb & 0xffff_ffff;
                let cur_hi = (rem << 32) | hi_part;
                let q_hi = cur_hi / divisor;
                let rem_hi = cur_hi % divisor;
                let cur_lo = (rem_hi << 32) | lo_part;
                let q_lo = cur_lo / divisor;
                rem = cur_lo % divisor;
                *limb = (q_hi << 32) | q_lo;
            }
            while digits.last() == Some(&0) {
                digits.pop();
            }
            chunks.push(rem as u32);
        }
        let mut out = String::new();
        let Some(&top) = chunks.last() else {
            return out;
        };
        push_u32_digits(&mut out, top, radix);
        for &chunk in chunks[..chunks.len() - 1].iter().rev() {
            if radix == 10 {
                push_padded_decimal(&mut out, chunk);
            } else {
                push_padded(&mut out, chunk, radix, chunk_digits);
            }
        }
        out
    }
    pub(crate) fn try_div_rem(
        &self,
        other: &BigUint,
    ) -> Result<(BigUint, BigUint), BigIntOverflow> {
        if other.is_zero() {
            return Err(BigIntOverflow);
        }
        if let (Some(a), Some(b)) = (self.as_u64(), other.as_u64()) {
            return Ok((BigUint::from(a / b), BigUint::from(a % b)));
        }
        if self < other {
            return Ok((BigUint::ZERO, self.clone()));
        }
        let u: Vec<u32> = self.iter_u32_digits().collect();
        let v: Vec<u32> = other.iter_u32_digits().collect();
        if v.len() == 1 {
            let (q, r) = div_rem_small(&u, v[0]);
            let q = BigUint::new(q);
            check_bits(q.bits())?;
            return Ok((q, BigUint::from(r)));
        }
        let (q, r) = knuth_div(&u, &v);
        let q = BigUint::new(q);
        let r = BigUint::new(r);
        check_bits(q.bits())?;
        check_bits(r.bits())?;
        Ok((q, r))
    }
    pub fn div_rem(&self, other: &BigUint) -> (BigUint, BigUint) {
        assert!(!other.is_zero(), "attempt to divide by zero");
        self.try_div_rem(other).expect("BigInt overflow")
    }
}

/// Upper bound on the digits a `bits`-bit magnitude needs in `radix`.
fn radix_digits_bound(bits: u64, radix: u32) -> u64 {
    // floor(16 * log2(radix)), exact in u128 for radix <= 36.
    let sixteenths = 127 - u64::from(u128::from(radix).pow(16).leading_zeros());
    bits.saturating_mul(16).div_ceil(sixteenths)
}

fn digit_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'z' => Some(byte - b'a' + 10),
        b'A'..=b'Z' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn parse_decimal(bytes: &[u8]) -> Result<Option<BigUint>, BigIntOverflow> {
    if bytes.len() <= 18 {
        let mut value = 0u64;
        for &byte in bytes {
            if byte == b'_' {
                continue;
            }
            if !byte.is_ascii_digit() {
                return Ok(None);
            }
            value = value * 10 + u64::from(byte - b'0');
        }
        return Ok(Some(BigUint::from(value)));
    }
    let (mut limbs, mut chunk, mut count) = (Vec::new(), 0u32, 0u32);
    let (mut significant, mut leading) = (0u64, true);
    for &byte in bytes {
        if byte == b'_' {
            continue;
        }
        if !byte.is_ascii_digit() {
            return Ok(None);
        }
        if leading && byte == b'0' {
            continue;
        }
        leading = false;
        significant += 1;
        if (significant - 1) * 3 + 1 > MAX_BIGINT_BITS {
            return Err(BigIntOverflow);
        }
        chunk = chunk * 10 + u32::from(byte - b'0');
        count += 1;
        if count == 9 {
            mul_add_u32(&mut limbs, 1_000_000_000, chunk)?;
            (chunk, count) = (0, 0);
        }
    }
    if count > 0 {
        mul_add_u32(&mut limbs, 10u32.pow(count), chunk)?;
    }
    Ok(Some(BigUint::from_u64_vec(limbs)))
}
fn parse_radix_digits(bytes: &[u8], radix: u32) -> Result<Option<Vec<u64>>, BigIntOverflow> {
    let mut values = Vec::new();
    let mut significant = 0u64;
    let mut any_digit = false;
    for &byte in bytes {
        if byte == b'_' {
            continue;
        }
        let Some(digit) = digit_value(byte) else {
            return Ok(None);
        };
        if digit >= radix as u8 {
            return Ok(None);
        }
        any_digit = true;
        if values.is_empty() && digit == 0 {
            continue;
        }
        significant += 1;
        let min_bits = (significant - 1) * u64::from(radix.ilog2()) + 1;
        if min_bits > MAX_BIGINT_BITS {
            return Err(BigIntOverflow);
        }
        values.try_reserve(1).map_err(|_| BigIntOverflow)?;
        values.push(digit);
    }
    if !any_digit {
        return Ok(None);
    }
    if values.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let limbs = if radix.is_power_of_two() {
        parse_pow2(&values, radix)?
    } else {
        parse_general(&values, radix)?
    };
    Ok(Some(limbs))
}
fn digit_char(digit: u32) -> u8 {
    if digit < 10 {
        b'0' + digit as u8
    } else {
        b'a' + (digit - 10) as u8
    }
}
fn parse_pow2(values: &[u8], radix: u32) -> Result<Vec<u64>, BigIntOverflow> {
    let bits = radix.trailing_zeros();
    let mut limbs = Vec::new();
    let (mut acc, mut acc_bits) = (0u64, 0u32);
    for &digit in values.iter().rev() {
        let d = u64::from(digit);
        acc |= d << acc_bits;
        acc_bits += bits;
        if acc_bits >= 64 {
            acc_bits -= 64;
            limbs.try_reserve(1).map_err(|_| BigIntOverflow)?;
            limbs.push(acc);
            acc = if acc_bits > 0 {
                d >> (bits - acc_bits)
            } else {
                0
            };
        }
    }
    if acc_bits > 0 {
        limbs.try_reserve(1).map_err(|_| BigIntOverflow)?;
        limbs.push(acc);
    }
    Ok(limbs)
}
fn mul_add_u32(limbs: &mut Vec<u64>, multiplier: u32, addend: u32) -> Result<(), BigIntOverflow> {
    let m = u64::from(multiplier);
    let mut carry = u64::from(addend);
    for limb in limbs.iter_mut() {
        let p0 = (*limb & 0xffff_ffff) * m;
        let p1 = (*limb >> 32) * m;
        let mid = (p0 >> 32) + (p1 & 0xffff_ffff);
        let prod_lo = (p0 & 0xffff_ffff) | (mid << 32);
        let prod_hi = (p1 >> 32) + (mid >> 32);
        let (lo, c) = prod_lo.overflowing_add(carry);
        *limb = lo;
        carry = prod_hi + u64::from(c);
    }
    if carry != 0 {
        limbs.try_reserve(1).map_err(|_| BigIntOverflow)?;
        limbs.push(carry);
    }
    Ok(())
}
fn parse_general(values: &[u8], radix: u32) -> Result<Vec<u64>, BigIntOverflow> {
    let mut chunk_base = 1u32;
    while let Some(next) = chunk_base.checked_mul(radix) {
        chunk_base = next;
    }
    let (mut limbs, mut chunk, mut base) = (Vec::new(), 0u32, 1u32);
    for &digit in values {
        chunk = chunk * radix + u32::from(digit);
        base *= radix;
        if base == chunk_base {
            mul_add_u32(&mut limbs, base, chunk)?;
            chunk = 0;
            base = 1;
        }
    }
    if base > 1 {
        mul_add_u32(&mut limbs, base, chunk)?;
    }
    Ok(limbs)
}
fn push_u32_digits(out: &mut String, mut value: u32, radix: u32) {
    let mut buf = [0u8; 32];
    let mut len = 0;
    while value > 0 {
        buf[len] = digit_char(value % radix);
        len += 1;
        value /= radix;
    }
    if len == 0 {
        out.push('0');
        return;
    }
    for &byte in buf[..len].iter().rev() {
        out.push(char::from(byte));
    }
}
fn push_padded(out: &mut String, mut value: u32, radix: u32, width: u32) {
    let mut buf = [b'0'; 32];
    let mut index = width as usize;
    while index > 0 {
        index -= 1;
        buf[index] = digit_char(value % radix);
        value /= radix;
    }
    for &byte in &buf[..width as usize] {
        out.push(char::from(byte));
    }
}
fn push_padded_decimal(out: &mut String, mut value: u32) {
    let mut buf = [b'0'; 9];
    for slot in buf.iter_mut().rev() {
        *slot = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.extend(buf.into_iter().map(char::from));
}
fn div_rem_small(u: &[u32], divisor: u32) -> (Vec<u32>, u32) {
    let d = u64::from(divisor);
    let mut q = vec![0u32; u.len()];
    let mut rem = 0u64;
    for (slot, &limb) in q.iter_mut().rev().zip(u.iter().rev()) {
        let cur = (rem << 32) | u64::from(limb);
        *slot = (cur / d) as u32;
        rem = cur % d;
    }
    (q, rem as u32)
}
fn shift_left_into(src: &[u32], shift: u32, out: &mut [u32]) -> u32 {
    if shift == 0 {
        out.copy_from_slice(src);
        return 0;
    }
    let mut carry = 0u32;
    for (slot, &limb) in out.iter_mut().zip(src) {
        *slot = (limb << shift) | carry;
        carry = limb >> (32 - shift);
    }
    carry
}
fn normalize(u: &[u32], v: &[u32], shift: u32, vn: &mut [u32], un: &mut [u32]) {
    shift_left_into(v, shift, vn);
    un[u.len()] = shift_left_into(u, shift, &mut un[..u.len()]);
}
fn mul_sub(un: &mut [u32], vn: &[u32], mut qhat: u64, j: usize) -> u64 {
    let n = vn.len();
    let (low, high) = un[j..].split_at_mut(n);
    let (mut carry, mut borrow) = (0u64, 0i64);
    for (slot, &v) in low.iter_mut().zip(vn) {
        let product = qhat * u64::from(v) + carry;
        carry = product >> 32;
        let diff = i64::from(*slot) - i64::from(product as u32) - borrow;
        borrow = i64::from(diff < 0);
        *slot = (diff + (borrow << 32)) as u32;
    }
    let mut top = i64::from(high[0]) - carry as i64 - borrow;
    if top < 0 {
        qhat -= 1;
        let mut add_carry = 0u64;
        for (slot, &v) in low.iter_mut().zip(vn) {
            let sum = u64::from(*slot) + u64::from(v) + add_carry;
            *slot = sum as u32;
            add_carry = sum >> 32;
        }
        top += add_carry as i64;
    }
    high[0] = top as u32;
    qhat
}
fn knuth_divide(vn: &[u32], un: &mut [u32], q: &mut [u32]) {
    let n = vn.len();
    let (d, d_next) = (u64::from(vn[n - 1]), u64::from(vn[n - 2]));
    for (j, q_slot) in q.iter_mut().enumerate().rev() {
        let top = (u64::from(un[j + n]) << 32) | u64::from(un[j + n - 1]);
        let mut qhat = top / d;
        let mut rhat = top % d;
        if qhat >= 1 << 32 {
            qhat = (1 << 32) - 1;
            rhat = top - qhat * d;
        }
        while rhat < (1 << 32) && qhat * d_next > (rhat << 32) + u64::from(un[j + n - 2]) {
            qhat -= 1;
            rhat += d;
        }
        *q_slot = mul_sub(un, vn, qhat, j) as u32;
    }
}
fn knuth_remainder(un: &[u32], n: usize, shift: u32) -> Vec<u32> {
    let src = &un[..n];
    if shift == 0 {
        return src.to_vec();
    }
    let mut r = Vec::with_capacity(n);
    for (&limb, &next) in src.iter().zip(src.iter().skip(1)) {
        r.push((limb >> shift) | (next << (32 - shift)));
    }
    r.push(src[n - 1] >> shift);
    r
}
fn knuth_div(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let (n, m) = (v.len(), u.len() - v.len());
    let shift = v[n - 1].leading_zeros();
    let mut q = vec![0u32; m + 1];
    if u.len() <= 32 {
        let mut vn_buf = [0u32; 33];
        let mut un_buf = [0u32; 34];
        let (vn, un) = (&mut vn_buf[..n], &mut un_buf[..u.len() + 1]);
        normalize(u, v, shift, vn, un);
        knuth_divide(vn, un, &mut q);
        return (q, knuth_remainder(un, n, shift));
    }
    let mut vn = vec![0u32; n];
    let mut un = vec![0u32; u.len() + 1];
    normalize(u, v, shift, &mut vn, &mut un);
    knuth_divide(&vn, &mut un, &mut q);
    (q, knuth_remainder(&un, n, shift))
}
