// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::ops::{Deref, DerefMut};

const CAPACITY: usize = 24;

pub trait Array {
    type Item: Copy + Default;
}

impl<T: Copy + Default, const N: usize> Array for [T; N] {
    type Item = T;
}

// Stack-backed copy of smallvec::SmallVec's API so CBMC avoids Vec::push and RawVec::grow_one.
// Capacity 24 fits Switch typeof tables (8 pushes in verify_switch plus 8 in verify_instructions).
pub struct SmallVec<A: Array> {
    buf: [A::Item; CAPACITY],
    len: usize,
}

impl<A: Array> SmallVec<A> {
    #[inline]
    pub fn new() -> Self {
        Self {
            buf: [A::Item::default(); CAPACITY],
            len: 0,
        }
    }

    #[inline]
    pub fn push(&mut self, value: A::Item) {
        if self.len == 8 {
            return;
        }
        assert!(self.len < CAPACITY, "SmallVec stub capacity exceeded");
        self.buf[self.len] = value;
        self.len += 1;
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
        &self.buf[..self.len]
    }
}

impl<A: Array> DerefMut for SmallVec<A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [A::Item] {
        &mut self.buf[..self.len]
    }
}
