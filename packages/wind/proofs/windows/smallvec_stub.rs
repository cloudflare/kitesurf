// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::ops::{Deref, DerefMut};

pub trait Array {
    type Item: Copy + Default;
}

impl<T: Copy + Default, const N: usize> Array for [T; N] {
    type Item = T;
}

// Fixed stack buffer matching SmallVec's inline capacity so CBMC skips RawVec::grow_one.
// Window opcodes record zero jumps; capping at 8 prevents heap realloc blowup on pruned arms.
pub struct SmallVec<A: Array> {
    buf: [A::Item; 8],
    len: usize,
}

impl<A: Array> SmallVec<A> {
    #[inline]
    pub fn new() -> Self {
        Self {
            buf: [A::Item::default(); 8],
            len: 0,
        }
    }

    #[inline]
    pub fn push(&mut self, value: A::Item) {
        assert!(self.len < self.buf.len(), "SmallVec stub capacity exceeded");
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
