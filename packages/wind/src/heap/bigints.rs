// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInts that an operation creates. Most are dead soon, and the next ones take their buffers.
//! Otherwise `malloc` and `free` would take a good part of the time that such programs run.

use num_bigint::BigInt;

use super::Heap;
use crate::builtins::bigint_words::{Kernel, Words};
use crate::value::BigIntId;

const SMALLEST: usize = 4;
const SIZES: usize = 4;
/// About as many of one size as a program creates between two collections. A burst of more must
/// not keep its memory afterwards.
const MAX_SPARE: usize = 8192;

#[derive(Clone, Debug, Default)]
pub(crate) struct SpareBigInts([Vec<BigInt>; SIZES]);

/// `num_bigint` moves a value to a smaller buffer when it uses less than half of the one it has.
/// So each value gets the smallest size that it fits in, and one word needs no buffer.
fn size_for(len: usize) -> Option<usize> {
    let size = len.div_ceil(SMALLEST).next_power_of_two().trailing_zeros() as usize;
    (len > 1 && size < SIZES).then_some(size)
}

impl SpareBigInts {
    fn fill(&mut self, words: &Words) -> BigInt {
        let digits = words.digits();
        let Some(size) = size_for(digits.len()) else {
            return BigInt::from_slice(words.sign(), digits);
        };
        if let Some(mut spare) = self.0[size].pop() {
            spare.assign_from_slice(words.sign(), digits);
            return spare;
        }
        let mut buffer = Vec::with_capacity(SMALLEST << size);
        buffer.extend_from_slice(digits);
        BigInt::new(words.sign(), buffer)
    }

    pub(crate) fn keep(&mut self, value: BigInt) {
        if let Some(size) = size_for(value.iter_u32_digits().len())
            && self.0[size].len() < MAX_SPARE
        {
            self.0[size].push(value);
        }
    }
}

impl Heap {
    /// Stores the result of an operation on two BigInts, or returns `None` when the kernel leaves
    /// them to the general code.
    pub(crate) fn merge_bigints(
        &mut self,
        left: BigIntId,
        right: BigIntId,
        kernel: Kernel,
    ) -> Option<BigIntId> {
        let Self { bigints, words, .. } = self;
        kernel(
            bigints.get_raw(left.raw())?,
            bigints.get_raw(right.raw())?,
            words,
        )?;
        Some(self.store_words())
    }

    pub(crate) fn cut_bigint(
        &mut self,
        value: BigIntId,
        bits: u32,
        kernel: fn(&BigInt, u32, &mut Words) -> Option<()>,
    ) -> Option<BigIntId> {
        let Self { bigints, words, .. } = self;
        kernel(bigints.get_raw(value.raw())?, bits, words)?;
        Some(self.store_words())
    }

    fn store_words(&mut self) -> BigIntId {
        let value = self.spare_bigints.fill(&self.words);
        self.alloc_bigint(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::bigint_words::sub;
    use crate::host::NoopHostHooks;
    use crate::value::Value;

    #[test]
    fn a_new_value_takes_the_buffer_of_a_dead_one() {
        let sizes = [1u32, 33, 64, 120, 129, 250, 256, 500, 513, 1000, 1100];
        let number = |bits: u32| (BigInt::ONE << bits) - 3;
        let mut heap = Heap::new();
        let kept = heap.alloc_bigint(number(250));
        let three = heap.alloc_bigint(BigInt::from(3));
        for _ in 0..3 {
            for bits in sizes {
                let power = heap.alloc_bigint(BigInt::ONE << bits);
                let id = heap.merge_bigints(power, three, sub).expect("small");
                assert_eq!(heap.bigint(id), Some(&number(bits)), "{bits}");
            }
            let roots = [kept, three].map(Value::from_bigint);
            crate::gc::collect(&mut heap, &roots, &mut NoopHostHooks);
            assert!(heap.spare_bigints.0.iter().all(|spare| spare.len() > 1));
            assert_eq!(heap.bigint(kept), Some(&number(250)));
            assert_eq!(heap.miscounted(), []);
        }
    }
}
