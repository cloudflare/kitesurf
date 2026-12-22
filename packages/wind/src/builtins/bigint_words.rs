// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arithmetic on BigInts of up to 1,280 bits that needs no memory of its own. Cryptography does
//! little else, and there an allocation takes about as long as the operation.

use num_bigint::{BigInt, Sign};

/// Enough for the product of two numbers of 640 bits. Larger ones take so long that it does not
/// matter how they are stored.
const MAX_WORDS: usize = 40;
const WORD_BITS: u32 = u32::BITS;

/// Where an operation leaves its result, lowest word first. WebAssembly multiplies words of 32
/// bits exactly, and one buffer for all operations need not be cleared or copied each time.
#[derive(Clone, Debug)]
pub(crate) struct Words {
    negative: bool,
    len: usize,
    words: [u32; MAX_WORDS],
    divisor: Divisor,
}

impl Default for Words {
    fn default() -> Self {
        let words = [0; MAX_WORDS];
        Self {
            negative: false,
            len: 0,
            words,
            divisor: Divisor {
                len: 0,
                shift: 0,
                words,
                top: 0,
                next: 0,
                inverse: 0,
            },
        }
    }
}

/// An operation returns `None` for operands that it leaves to the general code.
/// It must not expect anything of what is in the words before.
pub(crate) type Kernel = fn(&BigInt, &BigInt, &mut Words) -> Option<()>;

impl Words {
    /// The result is in the first `len` words. Some of the upper ones may be zero, but a BigInt
    /// must not have those.
    fn finish(&mut self, len: usize, negative: bool) -> Option<()> {
        let used = self.words[..len].iter().rposition(|&word| word != 0);
        self.len = used.map_or(0, |last| last + 1);
        self.negative = negative && self.len > 0;
        Some(())
    }

    pub(crate) fn digits(&self) -> &[u32] {
        &self.words[..self.len]
    }

    pub(crate) fn sign(&self) -> Sign {
        match (self.len, self.negative) {
            (0, _) => Sign::NoSign,
            (_, true) => Sign::Minus,
            _ => Sign::Plus,
        }
    }
}

fn is_negative(value: &BigInt) -> bool {
    value.sign() == Sign::Minus
}

pub(crate) fn add(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    sum(a, b, is_negative(b), out)
}

pub(crate) fn sub(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    sum(a, b, !is_negative(b), out)
}

fn sum(a: &BigInt, b: &BigInt, b_negative: bool, out: &mut Words) -> Option<()> {
    let (mut x, mut y) = (a.iter_u32_digits(), b.iter_u32_digits());
    let len = x.len().max(y.len());
    if len >= MAX_WORDS {
        return None;
    }
    if is_negative(a) == b_negative {
        let mut carry = 0u64;
        for slot in &mut out.words[..len] {
            carry += u64::from(x.next().unwrap_or(0)) + u64::from(y.next().unwrap_or(0));
            *slot = carry as u32;
            carry >>= WORD_BITS;
        }
        out.words[len] = carry as u32;
        return out.finish(len + 1, b_negative);
    }
    let mut borrow = 0i64;
    for slot in &mut out.words[..len] {
        borrow += i64::from(x.next().unwrap_or(0)) - i64::from(y.next().unwrap_or(0));
        *slot = borrow as u32;
        borrow >>= WORD_BITS;
    }
    if borrow == 0 {
        return out.finish(len, !b_negative);
    }
    // The second one is larger. So this is not the absolute value of the result, but its two's
    // complement.
    negate(&mut out.words[..len]);
    out.finish(len, b_negative)
}

fn negate(words: &mut [u32]) {
    let mut carry = true;
    for slot in words {
        (*slot, carry) = (!*slot).overflowing_add(u32::from(carry));
    }
}

pub(crate) fn mul(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    let count = b.iter_u32_digits().len();
    let len = a.iter_u32_digits().len() + count;
    if len > MAX_WORDS {
        return None;
    }
    if len == count || count == 0 {
        return out.finish(0, false);
    }
    for (at, digit) in a.iter_u32_digits().enumerate() {
        let mut carry = 0u64;
        let row = &mut out.words[at..];
        for (slot, other) in row.iter_mut().zip(b.iter_u32_digits()) {
            let before = if at == 0 { 0 } else { *slot };
            carry += u64::from(digit) * u64::from(other) + u64::from(before);
            *slot = carry as u32;
            carry >>= WORD_BITS;
        }
        row[count] = carry as u32;
    }
    out.finish(len, is_negative(a) != is_negative(b))
}

pub(crate) fn div(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    let Words { words, divisor, .. } = out;
    divisor.set(b)?;
    let mut rest = [0; MAX_WORDS];
    divisor.reduce(a, &mut rest, |at, word| words[at] = word)?;
    let len = (a.iter_u32_digits().len() + 1).saturating_sub(divisor.len);
    out.finish(len, is_negative(a) != is_negative(b))
}

pub(crate) fn rem(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    let Words { words, divisor, .. } = out;
    divisor.set(b)?;
    divisor.reduce(a, words, |_, _| {})?;
    let len = divisor.len;
    shift_down(&mut words[..len], divisor.shift);
    out.finish(len, is_negative(a))
}

/// A divisor that is shifted until its highest bit is set. The estimates for the words of the
/// quotient rely on that.
#[derive(Clone, Debug)]
struct Divisor {
    len: usize,
    shift: u32,
    words: [u32; MAX_WORDS],
    top: u32,
    next: u32,
    inverse: u32,
}

impl Divisor {
    fn set(&mut self, value: &BigInt) -> Option<()> {
        let digits = value.iter_u32_digits();
        let len = digits.len();
        if len > MAX_WORDS {
            return None;
        }
        self.len = len;
        self.shift = digits.last()?.leading_zeros();
        load(value, self.shift, &mut self.words);
        self.top = self.words[len - 1];
        self.next = if len > 1 { self.words[len - 2] } else { 0 };
        // One division here replaces one for each word of the quotient.
        // See "Improved division by invariant integers" by Möller and Granlund.
        self.inverse = (u64::MAX / u64::from(self.top)) as u32;
        Some(())
    }

    /// Divides the absolute value of `value`, passes on each word of the quotient and leaves the
    /// shifted remainder in `rest`. This is algorithm D of Knuth.
    fn reduce(
        &self,
        value: &BigInt,
        rest: &mut [u32; MAX_WORDS],
        mut quotient: impl FnMut(usize, u32),
    ) -> Option<()> {
        let len = value.iter_u32_digits().len() + 1;
        if len > MAX_WORDS {
            return None;
        }
        load(value, self.shift, rest);
        if let Some(unused) = rest.get_mut(len..self.len) {
            unused.fill(0);
        }
        for at in (0..len.saturating_sub(self.len)).rev() {
            quotient(at, self.reduce_window(&mut rest[at..=at + self.len]));
        }
        Some(())
    }

    /// Takes the divisor away from `window` as often as possible and returns how often that was.
    /// The window has one word more than the divisor.
    fn reduce_window(&self, window: &mut [u32]) -> u32 {
        let high = window[self.len];
        let middle = window[self.len - 1];
        let low = if self.len > 1 {
            window[self.len - 2]
        } else {
            0
        };
        let (mut guess, mut rest) = if high < self.top {
            let (guess, rest) = self.divide_two(high, middle);
            (u64::from(guess), u64::from(rest))
        } else {
            let rest = u64::from(middle) + u64::from(self.top);
            (u64::from(u32::MAX), rest)
        };
        while rest <= u64::from(u32::MAX)
            && guess * u64::from(self.next) > (rest << WORD_BITS | u64::from(low))
        {
            guess -= 1;
            rest += u64::from(self.top);
        }
        if self.subtract(window, guess) {
            self.add_back(window);
            guess -= 1;
        }
        guess as u32
    }

    /// Divides two words by the top word of the divisor. `high` has to be smaller than that word,
    /// or the quotient does not fit.
    fn divide_two(&self, high: u32, low: u32) -> (u32, u32) {
        let pair = u64::from(high) << WORD_BITS | u64::from(low);
        let estimate = u64::from(self.inverse) * u64::from(high) + pair;
        let mut quotient = ((estimate >> WORD_BITS) as u32).wrapping_add(1);
        let mut rest = low.wrapping_sub(quotient.wrapping_mul(self.top));
        if rest > estimate as u32 {
            quotient = quotient.wrapping_sub(1);
            rest = rest.wrapping_add(self.top);
        }
        if rest >= self.top {
            quotient = quotient.wrapping_add(1);
            rest -= self.top;
        }
        (quotient, rest)
    }

    /// Returns whether that was once too often. The estimate is right nearly always, so this is
    /// cheaper than a better estimate.
    fn subtract(&self, window: &mut [u32], times: u64) -> bool {
        let (mut carry, mut borrow) = (0u64, 0i64);
        for (slot, &word) in window.iter_mut().zip(&self.words[..self.len]) {
            carry += times * u64::from(word);
            borrow += i64::from(*slot) - i64::from(carry as u32);
            *slot = borrow as u32;
            carry >>= WORD_BITS;
            borrow >>= WORD_BITS;
        }
        borrow += i64::from(window[self.len]) - carry as i64;
        window[self.len] = borrow as u32;
        borrow < 0
    }

    fn add_back(&self, window: &mut [u32]) {
        let mut carry = 0u64;
        for (slot, &word) in window.iter_mut().zip(&self.words[..self.len]) {
            carry += u64::from(*slot) + u64::from(word);
            *slot = carry as u32;
            carry >>= WORD_BITS;
        }
        window[self.len] = window[self.len].wrapping_add(carry as u32);
    }
}

/// Copies the absolute value of `value`, shifted up by less than one word. The bits above its last
/// word go into the one after it, if there is room for one.
fn load(value: &BigInt, shift: u32, out: &mut [u32]) {
    let mut carry = 0u64;
    let mut slots = out.iter_mut();
    for (digit, slot) in value.iter_u32_digits().zip(&mut slots) {
        carry |= u64::from(digit) << shift;
        *slot = carry as u32;
        carry >>= WORD_BITS;
    }
    if let Some(slot) = slots.next() {
        *slot = carry as u32;
    }
}

fn shift_down(words: &mut [u32], shift: u32) -> bool {
    let mut carry = 0u64;
    for slot in words.iter_mut().rev() {
        carry = carry << WORD_BITS | u64::from(*slot);
        *slot = (carry >> shift) as u32;
        carry &= (1 << shift) - 1;
    }
    carry != 0
}

fn shift_amount(value: &BigInt) -> Option<(usize, u32)> {
    let mut digits = value.iter_u32_digits();
    if is_negative(value) || digits.len() > 1 {
        return None;
    }
    let amount = digits.next().unwrap_or(0);
    Some(((amount / WORD_BITS) as usize, amount % WORD_BITS))
}

pub(crate) fn shl(a: &BigInt, amount: &BigInt, out: &mut Words) -> Option<()> {
    let (skip, shift) = shift_amount(amount)?;
    let len = a.iter_u32_digits().len().saturating_add(skip) + 1;
    if len > MAX_WORDS {
        return None;
    }
    out.words[..skip].fill(0);
    load(a, shift, &mut out.words[skip..]);
    out.finish(len, is_negative(a))
}

/// The specification rounds down. So a negative number that loses a set bit ends up one further
/// away from zero.
pub(crate) fn shr(a: &BigInt, amount: &BigInt, out: &mut Words) -> Option<()> {
    let (skip, shift) = shift_amount(amount)?;
    let digits = a.iter_u32_digits();
    let len = digits.len();
    if len >= MAX_WORDS {
        return None;
    }
    let mut lost = false;
    for (at, digit) in digits.enumerate() {
        if at < skip {
            lost |= digit != 0;
        } else {
            out.words[at - skip] = digit;
        }
    }
    let kept = len.saturating_sub(skip);
    lost |= shift_down(&mut out.words[..kept], shift);
    out.words[kept] = 0;
    if lost && is_negative(a) {
        let mut carry = true;
        for slot in &mut out.words[..=kept] {
            (*slot, carry) = slot.overflowing_add(u32::from(carry));
        }
    }
    out.finish(kept + 1, is_negative(a))
}

pub(crate) fn and(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    combine(a, b, out, |x, y| x & y)
}

pub(crate) fn or(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    combine(a, b, out, |x, y| x | y)
}

pub(crate) fn xor(a: &BigInt, b: &BigInt, out: &mut Words) -> Option<()> {
    combine(a, b, out, |x, y| x ^ y)
}

/// Negative numbers would need their two's complement here. Masks are not negative, so those
/// are left to the general code.
fn combine(a: &BigInt, b: &BigInt, out: &mut Words, merge: impl Fn(u32, u32) -> u32) -> Option<()> {
    let (mut x, mut y) = (a.iter_u32_digits(), b.iter_u32_digits());
    let len = x.len().max(y.len());
    if len > MAX_WORDS || is_negative(a) || is_negative(b) {
        return None;
    }
    for slot in &mut out.words[..len] {
        *slot = merge(x.next().unwrap_or(0), y.next().unwrap_or(0));
    }
    out.finish(len, false)
}

pub(crate) fn as_uint_n(value: &BigInt, bits: u32, out: &mut Words) -> Option<()> {
    let len = bits.div_ceil(WORD_BITS) as usize;
    if len > MAX_WORDS {
        return None;
    }
    let mut digits = value.iter_u32_digits();
    for slot in &mut out.words[..len] {
        *slot = digits.next().unwrap_or(0);
    }
    if is_negative(value) {
        negate(&mut out.words[..len]);
    }
    cut(&mut out.words[..len], bits);
    out.finish(len, false)
}

pub(crate) fn as_int_n(value: &BigInt, bits: u32, out: &mut Words) -> Option<()> {
    as_uint_n(value, bits, out)?;
    let Some(last) = bits.checked_sub(1) else {
        return Some(());
    };
    let len = (last / WORD_BITS) as usize + 1;
    if out.words[len - 1] >> (last % WORD_BITS) & 1 == 0 {
        return Some(());
    }
    negate(&mut out.words[..len]);
    cut(&mut out.words[..len], bits);
    out.finish(len, true)
}

fn cut(words: &mut [u32], bits: u32) {
    if let Some(last) = words.last_mut()
        && !bits.is_multiple_of(WORD_BITS)
    {
        *last &= (1 << (bits % WORD_BITS)) - 1;
    }
}

#[cfg(test)]
#[path = "bigint_words_tests.rs"]
mod tests;
