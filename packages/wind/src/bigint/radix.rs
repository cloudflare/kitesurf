// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Radix parsing, formatting, and division helpers.

use super::BigUint;

impl BigUint {
    #[optimize(size)]
    pub fn parse_bytes(buf: &[u8], radix: u32) -> Option<BigUint> {
        if !(2..=36).contains(&radix) {
            return None;
        }
        let mut bytes = buf;
        if bytes.first() == Some(&b'+') && bytes.get(1) != Some(&b'+') {
            bytes = &bytes[1..];
        }
        if bytes.is_empty() || bytes[0] == b'_' {
            return None;
        }
        let mut values = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            if byte == b'_' {
                continue;
            }
            let digit = digit_value(byte)?;
            if digit >= radix as u8 {
                return None;
            }
            values.push(digit);
        }
        if values.is_empty() {
            return None;
        }
        let limbs = if radix.is_power_of_two() {
            parse_pow2(&values, radix)
        } else {
            parse_general(&values, radix)
        };
        Some(BigUint::new(limbs))
    }
    #[optimize(size)]
    pub fn to_str_radix(&self, radix: u32) -> String {
        assert!((2..=36).contains(&radix), "radix must be in 2..=36");
        if self.is_zero() {
            return "0".to_owned();
        }
        if radix.is_power_of_two() {
            self.to_str_pow2(radix)
        } else {
            self.to_str_general(radix)
        }
    }
    #[optimize(size)]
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
    #[optimize(size)]
    fn bits_at(&self, start: u64, count: u32) -> u32 {
        let index = (start / 32) as usize;
        let offset = (start % 32) as u32;
        let digits = self.digits();
        let low = digits.get(index).copied().unwrap_or(0) >> offset;
        let high = if offset + count > 32 {
            u64::from(digits.get(index + 1).copied().unwrap_or(0)) << (32 - offset)
        } else {
            0
        };
        ((u64::from(low) | high) & ((1u64 << count) - 1)) as u32
    }
    #[optimize(size)]
    fn to_str_general(&self, radix: u32) -> String {
        let mut chunk_base = 1u32;
        let mut chunk_digits = 0u32;
        while let Some(next) = chunk_base.checked_mul(radix) {
            chunk_base = next;
            chunk_digits += 1;
        }
        let mut digits = self.digits().to_vec();
        let mut chunks = Vec::new();
        let divisor = u64::from(chunk_base);
        while !digits.is_empty() {
            let mut rem = 0u64;
            for limb in digits.iter_mut().rev() {
                let cur = (rem << 32) | u64::from(*limb);
                *limb = (cur / divisor) as u32;
                rem = cur % divisor;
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
            push_padded(&mut out, chunk, radix, chunk_digits);
        }
        out
    }
    #[optimize(size)]
    pub fn div_rem(&self, other: &BigUint) -> (BigUint, BigUint) {
        assert!(!other.is_zero(), "attempt to divide by zero");
        if self < other {
            return (BigUint::ZERO, self.clone());
        }
        let (u, v) = (self.digits(), other.digits());
        if v.len() == 1 {
            let (q, r) = div_rem_small(u, v[0]);
            return (BigUint::new(q), BigUint::from(r));
        }
        let (q, r) = knuth_div(u, v);
        (BigUint::new(q), BigUint::new(r))
    }
}

#[optimize(size)]
fn digit_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'z' => Some(byte - b'a' + 10),
        b'A'..=b'Z' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn digit_char(digit: u32) -> u8 {
    if digit < 10 {
        b'0' + digit as u8
    } else {
        b'a' + (digit - 10) as u8
    }
}
#[optimize(size)]
fn parse_pow2(values: &[u8], radix: u32) -> Vec<u32> {
    let bits = radix.trailing_zeros();
    let mut limbs = Vec::new();
    let (mut acc, mut acc_bits) = (0u64, 0u32);
    for &digit in values.iter().rev() {
        acc |= u64::from(digit) << acc_bits;
        acc_bits += bits;
        if acc_bits >= 32 {
            acc_bits -= 32;
            limbs.push(acc as u32);
            acc >>= 32;
        }
    }
    if acc_bits > 0 {
        limbs.push(acc as u32);
    }
    limbs
}
#[optimize(size)]
fn mul_add_u32(limbs: &mut Vec<u32>, multiplier: u32, addend: u32) {
    let mut carry = u64::from(addend);
    for limb in limbs.iter_mut() {
        let product = u64::from(*limb) * u64::from(multiplier) + carry;
        *limb = product as u32;
        carry = product >> 32;
    }
    while carry != 0 {
        limbs.push(carry as u32);
        carry >>= 32;
    }
}
#[optimize(size)]
fn parse_general(values: &[u8], radix: u32) -> Vec<u32> {
    let mut chunk_base = 1u32;
    while let Some(next) = chunk_base.checked_mul(radix) {
        chunk_base = next;
    }
    let (mut limbs, mut chunk, mut base) = (Vec::new(), 0u32, 1u32);
    for &digit in values {
        chunk = chunk * radix + u32::from(digit);
        base *= radix;
        if base == chunk_base {
            mul_add_u32(&mut limbs, base, chunk);
            chunk = 0;
            base = 1;
        }
    }
    if base > 1 {
        mul_add_u32(&mut limbs, base, chunk);
    }
    limbs
}
#[optimize(size)]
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
#[optimize(size)]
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
#[optimize(size)]
fn div_rem_small(u: &[u32], divisor: u32) -> (Vec<u32>, u32) {
    let d = u64::from(divisor);
    let (mut q, mut rem) = (vec![0u32; u.len()], 0u64);
    for (i, &limb) in u.iter().enumerate().rev() {
        let cur = (rem << 32) | u64::from(limb);
        q[i] = (cur / d) as u32;
        rem = cur % d;
    }
    (q, rem as u32)
}
#[optimize(size)]
fn shift_left_into(src: &[u32], shift: u32, out: &mut Vec<u32>) -> u32 {
    if shift == 0 {
        out.extend_from_slice(src);
        return 0;
    }
    let mut carry = 0u32;
    for &limb in src {
        out.push((limb << shift) | carry);
        carry = limb >> (32 - shift);
    }
    carry
}
#[optimize(size)]
fn mul_sub(un: &mut [u32], vn: &[u32], mut qhat: u64, j: usize) -> u64 {
    let n = vn.len();
    let (mut carry, mut borrow) = (0u64, 0i64);
    for i in 0..n {
        let product = qhat * u64::from(vn[i]) + carry;
        carry = product >> 32;
        let diff = i64::from(un[j + i]) - i64::from(product as u32) - borrow;
        if diff < 0 {
            un[j + i] = (diff + (1i64 << 32)) as u32;
            borrow = 1;
        } else {
            un[j + i] = diff as u32;
            borrow = 0;
        }
    }
    let top = i64::from(un[j + n]) - carry as i64 - borrow;
    if top < 0 {
        qhat -= 1;
        let mut add_carry = 0u64;
        for i in 0..n {
            let sum = u64::from(un[j + i]) + u64::from(vn[i]) + add_carry;
            un[j + i] = sum as u32;
            add_carry = sum >> 32;
        }
        un[j + n] = (top + add_carry as i64) as u32;
    } else {
        un[j + n] = top as u32;
    }
    qhat
}
#[optimize(size)]
fn knuth_div(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let (n, m) = (v.len(), u.len() - v.len());
    let shift = v[n - 1].leading_zeros();
    let mut vn = Vec::with_capacity(n);
    let _ = shift_left_into(v, shift, &mut vn);
    let mut un = Vec::with_capacity(u.len() + 1);
    let carry = shift_left_into(u, shift, &mut un);
    un.push(carry);
    let mut q = vec![0u32; m + 1];
    let (d, d_next) = (u64::from(vn[n - 1]), u64::from(vn[n - 2]));
    for j in (0..=m).rev() {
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
        q[j] = mul_sub(&mut un, &vn, qhat, j) as u32;
    }
    let mut r = Vec::with_capacity(n);
    if shift == 0 {
        r.extend_from_slice(&un[..n]);
    } else {
        for i in 0..n {
            let next = if i + 1 < n { un[i + 1] } else { 0 };
            r.push((un[i] >> shift) | (next << (32 - shift)));
        }
    }
    (q, r)
}
