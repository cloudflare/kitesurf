// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

pub trait Array {
    type Item;
}

impl<T, const N: usize> Array for [T; N] {
    type Item = T;
}

// Zero-allocation SmallVec stub for non-jumping Family B opcodes.
// Any feasible jump push fails verification; unreachable jump arms skip Vec growth in CBMC.
pub struct SmallVec<A: Array>(PhantomData<A>);

impl<A: Array> SmallVec<A> {
    #[inline]
    pub fn new() -> Self {
        Self(PhantomData)
    }

    #[inline]
    pub fn push(&mut self, _value: A::Item) {
        kani::assert(false, "jump recorded for non-jumping Family B opcode");
    }
}

impl<A: Array> Default for SmallVec<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Array> Deref for SmallVec<A> {
    type Target = [A::Item];

    #[inline]
    fn deref(&self) -> &[A::Item] {
        &[]
    }
}

impl<A: Array> DerefMut for SmallVec<A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [A::Item] {
        &mut []
    }
}
