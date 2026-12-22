// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::builtins::bigint_ops;

struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u32
    }

    /// Many words are all zeros or ones, because there the estimates of a division are wrong
    /// most often and carries go furthest.
    fn number(&mut self, len: usize) -> BigInt {
        let words = (0..len).map(|_| match self.roll() % 8 {
            0 | 1 => 0,
            2 | 3 => u32::MAX,
            4 => 1 << 31,
            5 => self.roll() % 3,
            _ => self.roll(),
        });
        let words: Vec<u32> = words.collect();
        let sign = [Sign::Plus, Sign::Minus][self.roll() as usize % 2];
        BigInt::new(sign, words)
    }
}

/// The words are full of ones before. An operation that relies on zeros there fails, as it would
/// after a larger result.
fn value(kernel: impl Fn(&mut Words) -> Option<()>) -> Option<BigInt> {
    let mut out = Words {
        words: [u32::MAX; MAX_WORDS],
        ..Words::default()
    };
    kernel(&mut out)?;
    Some(BigInt::from_slice(out.sign(), out.digits()))
}

fn run(kernel: Kernel, a: &BigInt, b: &BigInt) -> Option<BigInt> {
    value(|out| kernel(a, b, out))
}

#[test]
fn every_operation_agrees_with_the_general_one() {
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    let rounds = if cfg!(feature = "gc_zeal") { 2 } else { 20 };
    let lengths = [0, 1, 2, 3, 4, 5, 8, 9, 12, 16, 17, 20, 24, 32, 38];
    for (x, y) in lengths.iter().flat_map(|&x| lengths.map(|y| (x, y))) {
        for _ in 0..rounds {
            let (a, b) = (dice.number(x), dice.number(y));
            assert_eq!(run(add, &a, &b), Some(&a + &b), "{a} + {b}");
            assert_eq!(run(sub, &a, &b), Some(&a - &b), "{a} - {b}");
            assert_eq!(run(sub, &a, &a), Some(BigInt::ZERO), "{a}");
            if let Some(product) = run(mul, &a, &b) {
                assert_eq!(product, &a * &b, "{a} * {b}");
            }
            assert_eq!(run(rem, &a, &b).is_none(), b.sign() == Sign::NoSign);
            assert_eq!(run(div, &a, &b).is_none(), b.sign() == Sign::NoSign);
            if b.sign() != Sign::NoSign {
                assert_eq!(run(rem, &a, &b), Some(&a % &b), "{a} % {b}");
                assert_eq!(run(div, &a, &b), Some(&a / &b), "{a} / {b}");
            }
            let shift = dice.roll() % (40 * 32);
            let amount = BigInt::from(shift);
            assert_eq!(run(shr, &a, &amount), Some(&a >> shift), "{a} >> {shift}");
            if let Some(shifted) = run(shl, &a, &amount) {
                assert_eq!(shifted, &a << shift, "{a} << {shift}");
            }
            let bits = [shift, 32 * (shift % 40), 0, 1][dice.roll() as usize % 4];
            let unsigned = bigint_ops::as_uint_n(bits, &a).ok();
            assert_eq!(
                value(|out| as_uint_n(&a, bits, out)),
                unsigned,
                "{bits} of {a}"
            );
            let signed = bigint_ops::as_int_n(bits, &a).ok();
            assert_eq!(
                value(|out| as_int_n(&a, bits, out)),
                signed,
                "{bits} of {a}, signed"
            );
            let (a, b) = (
                BigInt::from(a.into_parts().1),
                BigInt::from(b.into_parts().1),
            );
            assert_eq!(run(and, &a, &b), Some(&a & &b), "{a} & {b}");
            assert_eq!(run(or, &a, &b), Some(&a | &b), "{a} | {b}");
            assert_eq!(run(xor, &a, &b), Some(&a ^ &b), "{a} ^ {b}");
        }
    }
}

/// Multiples of the divisor and their neighbours are where a remainder is zero or nearly the
/// whole divisor.
#[test]
fn division_is_exact_next_to_multiples_of_the_divisor() {
    let mut dice = Dice(0x2545_F491_4F6C_DD1D);
    for len in [1, 2, 3, 8, 12, 16, 19] {
        for _ in 0..40 {
            let divisor = dice.number(len) * 2 + 1;
            let multiple: BigInt = &divisor * dice.number(len);
            for near in [&multiple - 1, multiple.clone(), &multiple + 1] {
                assert_eq!(run(rem, &near, &divisor), Some(&near % &divisor));
                assert_eq!(run(div, &near, &divisor), Some(&near / &divisor));
            }
        }
    }
}

#[test]
fn what_does_not_fit_is_left_to_the_general_code() {
    let large = (BigInt::ONE << 1280) - 1;
    let one = BigInt::ONE;
    assert!(run(add, &large, &one).is_none() && run(sub, &one, &large).is_none());
    assert!(run(mul, &large, &one).is_none() && run(rem, &large, &one).is_none());
    assert!(run(shl, &large, &one).is_none() && run(shr, &large, &one).is_none());
    assert!(run(shl, &one, &large).is_none() && run(shr, &one, &-&one).is_none());
    assert!(run(and, &one, &-&one).is_none());
    let half = (BigInt::ONE << 640) - 1;
    assert_eq!(run(mul, &half, &half), Some(&half * &half));
}

/// Fermat's little theorem for the prime of Curve25519. It takes some 500 products and
/// remainders, and the smallest mistake in any of them changes the result.
#[test]
fn operators_compute_powers_modulo_a_prime() {
    let source = "const p = 2n ** 255n - 19n; const pow = (base, exponent) => {
            let result = 1n;
            for (; exponent > 0n; exponent >>= 1n) {
                if (exponent & 1n) result = (result * base) % p;
                base = (base * base) % p;
            }
            return result };
        const attempt = (f) => { try { return f() } catch (e) { return e.name } };
        [pow(3n, p - 1n), pow(-3n, p - 2n) * -3n % p, attempt(() => p % 0n), attempt(() => 1n / 0n),
         attempt(() => p + 1), attempt(() => 1 * p), -7n % 5n, -7n / 2n, -7n >> 1n].join()";
    let expected = "1,1,RangeError,RangeError,TypeError,TypeError,-2,-3,-4";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok(expected));
}
