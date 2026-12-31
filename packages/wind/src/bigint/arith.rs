// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure 64-bit limb arithmetic for BigUint.
//! Keeps hot loops free of u32 packing and shrink reallocations.

#[cfg(not(target_pointer_width = "64"))]
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{BigIntOverflow, try_vec_with_capacity, try_vec_zeroed};

const KARATSUBA_THRESHOLD: usize = 24;

#[cfg(not(target_pointer_width = "64"))]
enum U32DigitsSource<'a> {
    Inline([u32; 2]),
    Heap(&'a [u64]),
}

#[cfg(not(target_pointer_width = "64"))]
pub struct U32Digits<'a> {
    source: U32DigitsSource<'a>,
    front: usize,
    back: usize,
}

#[cfg(not(target_pointer_width = "64"))]
impl<'a> U32Digits<'a> {
    pub(super) fn from_inline(lo: u32, hi: u32) -> Self {
        U32Digits {
            source: U32DigitsSource::Inline([lo, hi]),
            front: 0,
            back: if hi != 0 { 2 } else { usize::from(lo != 0) },
        }
    }

    pub(super) fn from_heap(limbs: &'a [u64]) -> Self {
        let back = match limbs.last() {
            None => 0,
            Some(&top) => limbs.len() * 2 - usize::from(top <= u64::from(u32::MAX)),
        };
        U32Digits {
            source: U32DigitsSource::Heap(limbs),
            front: 0,
            back,
        }
    }

    fn digit_at(&self, index: usize) -> u32 {
        match &self.source {
            U32DigitsSource::Inline([lo, hi]) => {
                if index.is_multiple_of(2) {
                    *lo
                } else {
                    *hi
                }
            }
            U32DigitsSource::Heap(limbs) => {
                let limb = limbs[index / 2];
                if index.is_multiple_of(2) {
                    limb as u32
                } else {
                    (limb >> 32) as u32
                }
            }
        }
    }
}

#[cfg(target_pointer_width = "64")]
pub struct U32Digits<'a> {
    limbs: &'a [u64],
    front: usize,
    back: usize,
}

#[cfg(target_pointer_width = "64")]
impl<'a> U32Digits<'a> {
    pub(super) fn from_limbs(limbs: &'a [u64]) -> Self {
        let back = match limbs.last() {
            None => 0,
            Some(&top) => limbs.len() * 2 - usize::from(top <= u64::from(u32::MAX)),
        };
        U32Digits {
            limbs,
            front: 0,
            back,
        }
    }

    fn digit_at(&self, index: usize) -> u32 {
        let limb = self.limbs[index / 2];
        if index.is_multiple_of(2) {
            limb as u32
        } else {
            (limb >> 32) as u32
        }
    }
}

impl Iterator for U32Digits<'_> {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        if self.front >= self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        Some(self.digit_at(index))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}

impl DoubleEndedIterator for U32Digits<'_> {
    fn next_back(&mut self) -> Option<u32> {
        if self.front >= self.back {
            return None;
        }
        self.back -= 1;
        Some(self.digit_at(self.back))
    }
}

impl ExactSizeIterator for U32Digits<'_> {
    fn len(&self) -> usize {
        self.back - self.front
    }
}

pub(crate) fn trim_slice(limbs: &[u64]) -> &[u64] {
    match limbs.iter().rposition(|&limb| limb != 0) {
        Some(last) => &limbs[..=last],
        None => &[],
    }
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
pub(super) fn mul_wide_portable(a: u64, b: u64) -> (u64, u64) {
    mul_wide_split(b, a & 0xffff_ffff, a >> 32)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn mul_wide(a: u64, b: u64) -> (u64, u64) {
    mul_wide_portable(a, b)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn mul_wide(a: u64, b: u64) -> (u64, u64) {
    super::wide::mul_wide(a, b)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
pub(super) fn mul_wide_split(b: u64, a_lo: u64, a_hi: u64) -> (u64, u64) {
    let (b_lo, b_hi) = (b & 0xffff_ffff, b >> 32);
    let p00 = a_lo * b_lo;
    let p01 = a_lo * b_hi;
    let p10 = a_hi * b_lo;
    let p11 = a_hi * b_hi;
    let mid = (p00 >> 32) + (p01 & 0xffff_ffff) + (p10 & 0xffff_ffff);
    let lo = (p00 & 0xffff_ffff) | (mid << 32);
    let hi = p11 + (p01 >> 32) + (p10 >> 32) + (mid >> 32);
    (hi, lo)
}

pub(super) fn add_limbs(a: &[u64], b: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if long.is_empty() {
        return Ok(Vec::new());
    }
    let may_carry = if long.len() == short.len() {
        long[long.len() - 1]
            .checked_add(short[short.len() - 1])
            .and_then(|s| s.checked_add(1))
            .is_none()
    } else {
        long[long.len() - 1] == u64::MAX
    };
    let (head, tail) = long.split_at(short.len());
    let mut out = try_vec_with_capacity(long.len() + usize::from(may_carry))?;
    let mut carry = false;
    for (&x, &y) in head.iter().zip(short) {
        let (s1, c1) = x.overflowing_add(y);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        out.push(s2);
        carry = c1 || c2;
    }
    for &x in tail {
        let (sum, wrapped) = x.overflowing_add(u64::from(carry));
        out.push(sum);
        carry = wrapped;
    }
    if carry {
        out.push(1);
    }
    Ok(out)
}

#[cfg(target_pointer_width = "64")]
pub(super) fn add_limbs_small(a: &[u64], b: &[u64]) -> super::Limbs {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut buf = [0u64; super::INLINE_LIMBS + 1];
    let mut carry = false;
    for (i, (&x, &y)) in long.iter().zip(short).enumerate() {
        let (s1, c1) = x.overflowing_add(y);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        buf[i] = s2;
        carry = c1 || c2;
    }
    for (i, &x) in long.iter().enumerate().skip(short.len()) {
        let (sum, wrapped) = x.overflowing_add(u64::from(carry));
        buf[i] = sum;
        carry = wrapped;
    }
    if carry {
        buf[long.len()] = 1;
    }
    let out_len = long.len() + usize::from(carry);
    super::Limbs::from_trimmed_slice(trim_slice(&buf[..out_len]))
}

#[cfg(target_pointer_width = "64")]
pub(super) fn sub_limbs_small(a: &[u64], b: &[u64]) -> Result<super::Limbs, BigIntOverflow> {
    if b.len() > a.len() {
        return Err(BigIntOverflow);
    }
    let mut buf = [0u64; super::INLINE_LIMBS];
    let mut borrow = false;
    for (i, &x) in a.iter().enumerate() {
        let y = b.get(i).copied().unwrap_or(0);
        let (d1, b1) = x.overflowing_sub(y);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        buf[i] = d2;
        borrow = b1 || b2;
    }
    if borrow {
        return Err(BigIntOverflow);
    }
    Ok(super::Limbs::from_trimmed_slice(trim_slice(
        &buf[..a.len()],
    )))
}

pub(super) fn sub_limbs(a: &[u64], b: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    let (mut a, mut b) = (a, b);
    if a.len() == b.len() {
        let mut len = a.len();
        while len > 0 && a[len - 1] == b[len - 1] {
            len -= 1;
        }
        a = &a[..len];
        b = &b[..len];
    }
    if a.is_empty() {
        return Ok(Vec::new());
    }
    let (head, tail) = a.split_at(a.len().min(b.len()));
    let mut out = try_vec_with_capacity(a.len())?;
    let mut borrow = false;
    for (&x, &y) in head.iter().zip(b) {
        let (d1, b1) = x.overflowing_sub(y);
        let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
        out.push(d2);
        borrow = b1 || b2;
    }
    for &x in tail {
        let (diff, wrapped) = x.overflowing_sub(u64::from(borrow));
        out.push(diff);
        borrow = wrapped;
    }
    if borrow {
        return Err(BigIntOverflow);
    }
    Ok(out)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn mul_by_u64_portable(limbs: &[u64], scalar: u64) -> Result<Vec<u64>, BigIntOverflow> {
    if scalar == 0 || limbs.is_empty() {
        return Ok(Vec::new());
    }
    if scalar == 1 {
        let mut out = try_vec_with_capacity(limbs.len())?;
        out.extend_from_slice(limbs);
        return Ok(out);
    }
    let (s_lo, s_hi) = (scalar & 0xffff_ffff, scalar >> 32);
    let may_carry = limbs[limbs.len() - 1].leading_zeros() + scalar.leading_zeros() < 64;
    let mut out = try_vec_with_capacity(limbs.len() + usize::from(may_carry))?;
    let mut carry = 0u64;
    if s_hi == 0 {
        for &limb in limbs {
            let p0 = (limb & 0xffff_ffff) * s_lo;
            let p1 = (limb >> 32) * s_lo;
            let mid = (p0 >> 32) + (p1 & 0xffff_ffff);
            let prod_lo = (p0 & 0xffff_ffff) | (mid << 32);
            let prod_hi = (p1 >> 32) + (mid >> 32);
            let (lo, c) = prod_lo.overflowing_add(carry);
            out.push(lo);
            carry = prod_hi + u64::from(c);
        }
    } else {
        for &limb in limbs {
            let (prod_hi, prod_lo) = mul_wide_split(limb, s_lo, s_hi);
            let (lo, c) = prod_lo.overflowing_add(carry);
            out.push(lo);
            carry = prod_hi + u64::from(c);
        }
    }
    if carry != 0 {
        out.push(carry);
    }
    Ok(out)
}

#[cfg(target_pointer_width = "64")]
pub(super) fn mul_by_u64_small(limbs: &[u64], scalar: u64) -> super::Limbs {
    if scalar == 0 || limbs.is_empty() {
        return super::Limbs::from_u64(0);
    }
    if scalar == 1 {
        return super::Limbs::from_trimmed_slice(limbs);
    }
    let mut buf = [0u64; super::INLINE_LIMBS + 1];
    #[cfg(target_arch = "x86_64")]
    let carry = super::wide::mul_by_u64_into(limbs, scalar, &mut buf[..limbs.len()]);
    #[cfg(not(target_arch = "x86_64"))]
    let carry = {
        let (s_lo, s_hi) = (scalar & 0xffff_ffff, scalar >> 32);
        let mut carry = 0u64;
        for (slot, &limb) in buf[..limbs.len()].iter_mut().zip(limbs) {
            let (prod_hi, prod_lo) = mul_wide_split(limb, s_lo, s_hi);
            let (lo, c) = prod_lo.overflowing_add(carry);
            *slot = lo;
            carry = prod_hi + u64::from(c);
        }
        carry
    };
    if carry != 0 {
        buf[limbs.len()] = carry;
    }
    super::Limbs::from_trimmed_slice(trim_slice(&buf[..limbs.len() + usize::from(carry != 0)]))
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn mul_by_u64(limbs: &[u64], scalar: u64) -> Result<Vec<u64>, BigIntOverflow> {
    mul_by_u64_portable(limbs, scalar)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn mul_by_u64(limbs: &[u64], scalar: u64) -> Result<Vec<u64>, BigIntOverflow> {
    if scalar == 0 || limbs.is_empty() {
        return Ok(Vec::new());
    }
    if scalar == 1 {
        let mut out = try_vec_with_capacity(limbs.len())?;
        out.extend_from_slice(limbs);
        return Ok(out);
    }
    let may_carry = limbs[limbs.len() - 1].leading_zeros() + scalar.leading_zeros() < 64;
    let mut out = try_vec_with_capacity(limbs.len() + usize::from(may_carry))?;
    super::wide::mul_by_u64_push(limbs, scalar, &mut out);
    Ok(out)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn mul_schoolbook_portable(
    outer: &[u64],
    inner: &[u64],
) -> Result<Vec<u64>, BigIntOverflow> {
    if outer.is_empty() || inner.is_empty() {
        return Ok(Vec::new());
    }
    let drop_top =
        outer[outer.len() - 1].leading_zeros() + inner[inner.len() - 1].leading_zeros() >= 64;
    let mut out = try_vec_zeroed(outer.len() + inner.len() - usize::from(drop_top))?;
    let x = outer[0];
    if x != 0 {
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let mut carry = 0u64;
        for (slot, &y) in out[..inner.len()].iter_mut().zip(inner) {
            carry = mul_first_half(slot, y, x_lo, x_hi, carry);
        }
        if let Some(slot) = out.get_mut(inner.len()) {
            *slot = carry;
        }
    }
    for (i, &x) in outer.iter().enumerate().skip(1) {
        if x == 0 {
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let (head, rest) = out.split_at_mut(i + inner.len());
        let mut carry = 0u64;
        for (slot, &y) in head[i..].iter_mut().zip(inner) {
            carry = mac_half(slot, y, x_lo, x_hi, carry);
        }
        if let Some(slot) = rest.first_mut() {
            *slot = carry;
        }
    }
    Ok(out)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn mul_schoolbook(outer: &[u64], inner: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    mul_schoolbook_portable(outer, inner)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn mul_schoolbook(outer: &[u64], inner: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    if outer.is_empty() || inner.is_empty() {
        return Ok(Vec::new());
    }
    let drop_top =
        outer[outer.len() - 1].leading_zeros() + inner[inner.len() - 1].leading_zeros() >= 64;
    let mut out = try_vec_zeroed(outer.len() + inner.len() - usize::from(drop_top))?;
    super::wide::mul_schoolbook_vec(outer, inner, &mut out);
    Ok(out)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn sqr_schoolbook_portable(a: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    if a.is_empty() {
        return Ok(Vec::new());
    }
    let n = a.len();
    let mut out = try_vec_zeroed(2 * n)?;
    for i in 0..n - 1 {
        let x = a[i];
        if x == 0 {
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let (head, rest) = out.split_at_mut(i + n);
        let mut carry = 0u64;
        for (slot, &y) in head[2 * i + 1..].iter_mut().zip(&a[i + 1..]) {
            carry = mac_half(slot, y, x_lo, x_hi, carry);
        }
        if let Some(slot) = rest.first_mut() {
            *slot = carry;
        }
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u64;
    for (pair, &x) in out.chunks_exact_mut(2).zip(a) {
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
    Ok(out)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn sqr_schoolbook(a: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    sqr_schoolbook_portable(a)
}

#[cfg(target_arch = "x86_64")]
pub(super) fn sqr_schoolbook(a: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    if a.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = try_vec_zeroed(2 * a.len())?;
    super::wide::sqr_schoolbook_into(a, &mut out);
    Ok(out)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[cold]
#[inline(never)]
fn zero_limbs(dst: &mut [u64]) {
    dst.fill(0);
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
fn mul_first_half(slot: &mut u64, digit: u64, x_lo: u64, x_hi: u64, carry: u64) -> u64 {
    let d_lo = digit & 0xffff_ffff;
    let d_hi = digit >> 32;
    let t0 = d_lo * x_lo + (carry & 0xffff_ffff);
    let m1 = (t0 >> 32) + d_lo * x_hi;
    let m2 = (m1 & 0xffff_ffff) + (carry >> 32) + d_hi * x_lo;
    *slot = (t0 & 0xffff_ffff) | (m2 << 32);
    d_hi * x_hi + (m1 >> 32) + (m2 >> 32)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
fn mac_half(slot: &mut u64, digit: u64, x_lo: u64, x_hi: u64, carry: u64) -> u64 {
    let d_lo = digit & 0xffff_ffff;
    let d_hi = digit >> 32;
    let s = *slot;
    let t0 = d_lo * x_lo + (s & 0xffff_ffff) + (carry & 0xffff_ffff);
    let m1 = (t0 >> 32) + (s >> 32) + d_lo * x_hi;
    let m2 = (m1 & 0xffff_ffff) + (carry >> 32) + d_hi * x_lo;
    *slot = (t0 & 0xffff_ffff) | (m2 << 32);
    d_hi * x_hi + (m1 >> 32) + (m2 >> 32)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
#[inline(always)]
pub(super) fn sqr_wide(x: u64) -> (u64, u64) {
    let lo = x & 0xffff_ffff;
    let hi = x >> 32;
    let p00 = lo * lo;
    let p01 = lo * hi;
    let p11 = hi * hi;
    let mid = (p00 >> 32) + ((p01 & 0xffff_ffff) << 1);
    let out_lo = (p00 & 0xffff_ffff) | (mid << 32);
    let out_hi = p11 + ((p01 >> 32) << 1) + (mid >> 32);
    (out_hi, out_lo)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn mul_schoolbook_into_portable(outer: &[u64], inner: &[u64], out: &mut [u64]) -> usize {
    if outer.is_empty() || inner.is_empty() {
        return 0;
    }
    let len = outer.len() + inner.len();
    let x = outer[0];
    if x != 0 {
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let mut carry = 0u64;
        for (slot, &y) in out[..inner.len()].iter_mut().zip(inner) {
            carry = mul_first_half(slot, y, x_lo, x_hi, carry);
        }
        out[inner.len()] = carry;
    } else {
        zero_limbs(&mut out[..=inner.len()]);
    }
    for (i, &x) in outer.iter().enumerate().skip(1) {
        if x == 0 {
            out[i + inner.len()] = 0;
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let (head, rest) = out.split_at_mut(i + inner.len());
        let mut carry = 0u64;
        for (slot, &y) in head[i..].iter_mut().zip(inner) {
            carry = mac_half(slot, y, x_lo, x_hi, carry);
        }
        rest[0] = carry;
    }
    len
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn mul_schoolbook_into(outer: &[u64], inner: &[u64], out: &mut [u64]) -> usize {
    mul_schoolbook_into_portable(outer, inner, out)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn mul_schoolbook_into(outer: &[u64], inner: &[u64], out: &mut [u64]) -> usize {
    super::wide::mul_schoolbook_into(outer, inner, out)
}

#[cfg(any(not(target_arch = "x86_64"), test))]
pub(super) fn sqr_schoolbook_into_portable(a: &[u64], out: &mut [u64]) -> usize {
    let n = a.len();
    if n == 0 {
        return 0;
    }
    if n == 1 {
        let (hi, lo) = mul_wide(a[0], a[0]);
        out[0] = lo;
        out[1] = hi;
        return 2;
    }
    let out = &mut out[..2 * n];
    out[0] = 0;
    out[2 * n - 1] = 0;
    let x0 = a[0];
    if x0 != 0 {
        let (x_lo, x_hi) = (x0 & 0xffff_ffff, x0 >> 32);
        let mut carry = 0u64;
        for (slot, &y) in out[1..n].iter_mut().zip(&a[1..]) {
            carry = mul_first_half(slot, y, x_lo, x_hi, carry);
        }
        out[n] = carry;
    } else {
        zero_limbs(&mut out[1..=n]);
    }
    for i in 1..n - 1 {
        let x = a[i];
        if x == 0 {
            out[i + n] = 0;
            continue;
        }
        let (x_lo, x_hi) = (x & 0xffff_ffff, x >> 32);
        let (head, rest) = out.split_at_mut(i + n);
        let mut carry = 0u64;
        for (slot, &y) in head[2 * i + 1..].iter_mut().zip(&a[i + 1..]) {
            carry = mac_half(slot, y, x_lo, x_hi, carry);
        }
        rest[0] = carry;
    }
    let mut dbl_carry = 0u64;
    for slot in &mut out[1..] {
        let v = *slot;
        *slot = (v << 1) | dbl_carry;
        dbl_carry = v >> 63;
    }
    let mut carry = 0u64;
    for (pair, &x) in out.chunks_exact_mut(2).zip(a) {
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
    2 * n
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn sqr_schoolbook_into(a: &[u64], out: &mut [u64]) -> usize {
    sqr_schoolbook_into_portable(a, out)
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn sqr_schoolbook_into(a: &[u64], out: &mut [u64]) -> usize {
    super::wide::sqr_schoolbook_into(a, out)
}

#[cfg(not(target_pointer_width = "64"))]
pub(super) fn mul_small_heap(a: &[u64], b: &[u64]) -> Box<[u64]> {
    let (outer, inner) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut buf = [0u64; 20];
    let len = mul_schoolbook_into(outer, inner, &mut buf[..outer.len() + inner.len()]);
    Box::from(trim_slice(&buf[..len]))
}

#[cfg(not(target_pointer_width = "64"))]
pub(super) fn sqr_small_heap(a: &[u64]) -> Box<[u64]> {
    let mut buf = [0u64; 20];
    let len = sqr_schoolbook_into(a, &mut buf[..2 * a.len()]);
    Box::from(trim_slice(&buf[..len]))
}

#[cfg(target_pointer_width = "64")]
pub(super) fn mul_small_limbs(a: &[u64], b: &[u64]) -> super::Limbs {
    let (outer, inner) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut buf = [0u64; 20];
    let len = mul_schoolbook_into(outer, inner, &mut buf[..outer.len() + inner.len()]);
    super::Limbs::from_trimmed_slice(trim_slice(&buf[..len]))
}

#[cfg(target_pointer_width = "64")]
pub(super) fn sqr_small_limbs(a: &[u64]) -> super::Limbs {
    let mut buf = [0u64; 20];
    let len = sqr_schoolbook_into(a, &mut buf[..2 * a.len()]);
    super::Limbs::from_trimmed_slice(trim_slice(&buf[..len]))
}

fn add_into(out: &mut [u64], src: &[u64], offset: usize) {
    let mut carry = false;
    for (i, &limb) in src.iter().enumerate() {
        let Some(slot) = out.get_mut(offset + i) else {
            return;
        };
        let (s1, c1) = slot.overflowing_add(limb);
        let (s2, c2) = s1.overflowing_add(u64::from(carry));
        *slot = s2;
        carry = c1 || c2;
    }
    let mut index = offset + src.len();
    while carry {
        let Some(slot) = out.get_mut(index) else {
            return;
        };
        let (sum, wrapped) = slot.overflowing_add(1);
        *slot = sum;
        carry = wrapped;
        index += 1;
    }
}

fn karatsuba(a: &[u64], b: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    let half = a.len().max(b.len()).div_ceil(2);
    let (a0, a1) = a.split_at(half.min(a.len()));
    let (b0, b1) = b.split_at(half.min(b.len()));
    let (a0, a1, b0, b1) = (
        trim_slice(a0),
        trim_slice(a1),
        trim_slice(b0),
        trim_slice(b1),
    );
    let a_sum = add_limbs(a0, a1)?;
    let b_sum = add_limbs(b0, b1)?;
    let z0 = mul_limbs(a0, b0)?;
    let z2 = mul_limbs(a1, b1)?;
    let z1 = mul_limbs(trim_slice(&a_sum), trim_slice(&b_sum))?;
    let z1 = sub_limbs(trim_slice(&z1), trim_slice(&z0))?;
    let z1 = sub_limbs(trim_slice(&z1), trim_slice(&z2))?;
    let mut out = try_vec_zeroed(a.len() + b.len())?;
    add_into(&mut out, trim_slice(&z0), 0);
    add_into(&mut out, trim_slice(&z1), half);
    add_into(&mut out, trim_slice(&z2), 2 * half);
    Ok(out)
}

fn sqr_karatsuba(a: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    let half = a.len().div_ceil(2);
    let (a0, a1) = a.split_at(half.min(a.len()));
    let (a0, a1) = (trim_slice(a0), trim_slice(a1));
    let sum = add_limbs(a0, a1)?;
    let z0 = sqr_limbs(a0)?;
    let z2 = sqr_limbs(a1)?;
    let z1 = sqr_limbs(trim_slice(&sum))?;
    let z1 = sub_limbs(trim_slice(&z1), trim_slice(&z0))?;
    let z1 = sub_limbs(trim_slice(&z1), trim_slice(&z2))?;
    let mut out = try_vec_zeroed(2 * a.len())?;
    add_into(&mut out, trim_slice(&z0), 0);
    add_into(&mut out, trim_slice(&z1), half);
    add_into(&mut out, trim_slice(&z2), 2 * half);
    Ok(out)
}

pub(super) fn mul_limbs(a: &[u64], b: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    if a.is_empty() || b.is_empty() {
        return Ok(Vec::new());
    }
    if a.len() == 1 {
        return mul_by_u64(b, a[0]);
    }
    if b.len() == 1 {
        return mul_by_u64(a, b[0]);
    }
    if a.len() >= KARATSUBA_THRESHOLD && b.len() >= KARATSUBA_THRESHOLD {
        return karatsuba(a, b);
    }
    let (outer, inner) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    mul_schoolbook(outer, inner)
}

pub(super) fn sqr_limbs(a: &[u64]) -> Result<Vec<u64>, BigIntOverflow> {
    if a.is_empty() {
        return Ok(Vec::new());
    }
    if a.len() >= KARATSUBA_THRESHOLD {
        return sqr_karatsuba(a);
    }
    sqr_schoolbook(a)
}

pub(super) fn shl_limbs(limbs: &[u64], shift: u64) -> Result<Vec<u64>, BigIntOverflow> {
    if limbs.is_empty() {
        return Ok(Vec::new());
    }
    let word_shift = (shift / 64) as usize;
    let bit_shift = (shift % 64) as u32;
    let top_carry = bit_shift != 0 && (limbs[limbs.len() - 1] >> (64 - bit_shift)) != 0;
    if word_shift == 0 && bit_shift != 0 {
        let mut out = try_vec_with_capacity(limbs.len() + usize::from(top_carry))?;
        let mut carry = 0u64;
        for &limb in limbs {
            out.push((limb << bit_shift) | carry);
            carry = limb >> (64 - bit_shift);
        }
        if top_carry {
            out.push(carry);
        }
        return Ok(out);
    }
    let mut out = try_vec_zeroed(word_shift + limbs.len() + usize::from(top_carry))?;
    if bit_shift == 0 {
        out[word_shift..word_shift + limbs.len()].copy_from_slice(limbs);
        return Ok(out);
    }
    let mut carry = 0u64;
    for (i, &limb) in limbs.iter().enumerate() {
        out[word_shift + i] = (limb << bit_shift) | carry;
        carry = limb >> (64 - bit_shift);
    }
    if top_carry {
        out[word_shift + limbs.len()] = carry;
    }
    Ok(out)
}

pub(super) fn shr_limbs(limbs: &[u64], shift: u64) -> Vec<u64> {
    let word_shift = shift / 64;
    if word_shift >= limbs.len() as u64 {
        return Vec::new();
    }
    let word_shift = word_shift as usize;
    let bit_shift = (shift % 64) as u32;
    let src = &limbs[word_shift..];
    if bit_shift == 0 {
        return src.to_vec();
    }
    let out_len = src.len() - usize::from((src[src.len() - 1] >> bit_shift) == 0);
    let mut out = Vec::with_capacity(out_len);
    let inv = 64 - bit_shift;
    for i in 0..src.len() - 1 {
        out.push((src[i] >> bit_shift) | (src[i + 1] << inv));
    }
    if out_len == src.len() {
        out.push(src[src.len() - 1] >> bit_shift);
    }
    out
}

pub(super) fn any_low_bits(limbs: &[u64], shift: u64) -> bool {
    if shift == 0 {
        return false;
    }
    let full_words = shift / 64;
    if full_words >= limbs.len() as u64 {
        return limbs.iter().any(|&limb| limb != 0);
    }
    let full_words = full_words as usize;
    if limbs[..full_words].iter().any(|&limb| limb != 0) {
        return true;
    }
    let bits = (shift % 64) as u32;
    bits != 0 && (limbs[full_words] & ((1u64 << bits) - 1)) != 0
}
