// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fixed-capacity Copy Vec substitute for bounded slab proofs (32-granule two-page model).
// Uses cap 4 for metadata lists and cap 32 for cells to keep CBMC state minimal.

use core::ops::{Deref, DerefMut};

pub type Vec<T> = SmallVec<T, 4>;
pub type CellVec<T> = SmallVec<T, 32>;

#[derive(Clone, Debug)]
pub struct SmallVec<T, const N: usize> {
    buf: [T; N],
    len: usize,
}

impl<T: Copy + Default, const N: usize> Default for SmallVec<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> SmallVec<T, N> {
    pub fn new() -> Self {
        Self {
            buf: [T::default(); N],
            len: 0,
        }
    }

    pub fn from_elem(elem: T, count: usize) -> Self {
        assert!(count <= N, "slab Vec count exceeded");
        Self {
            buf: [elem; N],
            len: count,
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.buf[self.len])
    }

    pub fn resize(&mut self, new_len: usize, value: T) {
        assert!(new_len <= N, "slab Vec resize overflow");
        if new_len > self.len {
            let mut i = self.len;
            while i < new_len {
                self.buf[i] = value;
                i += 1;
            }
        }
        self.len = new_len;
    }
}

impl<T, const N: usize> SmallVec<T, N> {
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        N
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[T] {
        &self.buf[..self.len]
    }

    #[inline(always)]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.buf[..self.len]
    }

    pub fn push(&mut self, value: T) {
        assert!(self.len < N, "slab Vec push overflow");
        self.buf[self.len] = value;
        self.len += 1;
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.len {
            self.len = new_len;
        }
    }

    pub fn shrink_to_fit(&mut self) {}
}

impl<T, const N: usize> Deref for SmallVec<T, N> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> DerefMut for SmallVec<T, N> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

#[macro_export]
macro_rules! slab_vec_lit {
    () => {
        $crate::slab_vec::Vec::new()
    };
    ($elem:expr; $n:expr) => {
        $crate::slab_vec::SmallVec::from_elem($elem, $n)
    };
    ($($x:expr),+ $(,)?) => {{
        let mut v = $crate::slab_vec::Vec::new();
        $(v.push($x);)+
        v
    }};
}
