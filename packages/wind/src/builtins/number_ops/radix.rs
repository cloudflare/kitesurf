// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bounded accumulation of integer digits in a radix, for `parseInt`.

use num_bigint::BigInt;

use super::super::bigint_ops::to_f64;

/// More significant digits than this can only be infinity in a Number.
pub(super) fn radix_digit_limit(radix: u8) -> usize {
    (1025.0 / f64::from(radix).log2()).ceil() as usize
}

pub(super) struct RadixAccumulator {
    pub(super) small: Option<u64>,
    pub(super) big: Option<BigInt>,
    pub(super) count: usize,
    pub(super) significant: usize,
    pub(super) limit: usize,
    pub(super) infinite: bool,
}

impl RadixAccumulator {
    pub(super) fn push(&mut self, base: u8, digit: u32) {
        self.count += 1;
        if self.infinite {
            return;
        }
        if digit == 0 && self.significant == 0 {
            return;
        }
        self.significant += 1;
        if self.significant > self.limit {
            self.infinite = true;
            self.small = None;
            self.big = None;
            return;
        }
        if let Some(value) = self.small {
            let next = value
                .checked_mul(u64::from(base))
                .and_then(|v| v.checked_add(u64::from(digit)));
            if let Some(next) = next {
                self.small = Some(next);
                return;
            }
            self.small = None;
            self.big = Some(BigInt::from(value) * BigInt::from(base) + BigInt::from(digit));
            return;
        }
        if let Some(big) = self.big.as_mut() {
            *big *= BigInt::from(base);
            *big += BigInt::from(digit);
        }
    }

    pub(super) fn magnitude(&self) -> f64 {
        if self.infinite {
            return f64::INFINITY;
        }
        if let Some(big) = &self.big {
            return to_f64(big);
        }
        match self.small {
            Some(value) => value as f64,
            None => 0.0,
        }
    }
}
