// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInts that an operation creates. The operation leaves them in a buffer of the heap, and
//! only here they get memory of their own.

use num_bigint::BigInt;

use super::Heap;
use crate::builtins::bigint_words::Kernel;
use crate::value::BigIntId;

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

    fn store_words(&mut self) -> BigIntId {
        let value = BigInt::from_slice(self.words.sign(), self.words.digits());
        self.alloc_bigint(value)
    }
}
