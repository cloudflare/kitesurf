// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fixed-capacity safe Vec substitute for bounded Kani proofs of Arena and slab code.
// Removes dynamic RawVec reallocation paths while preserving exact Vec slice semantics.

use core::fmt;
use core::ops::{Deref, DerefMut, RangeFrom};

use crate::BOUNDED_VEC_CAP;

#[derive(Clone)]
pub struct Vec<T> {
    buf: [T; BOUNDED_VEC_CAP],
    len: usize,
}

impl<T: fmt::Debug> fmt::Debug for Vec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl<T: Default> Default for Vec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Default> Vec<T> {
    pub fn new() -> Self {
        Self {
            buf: [T::default(), T::default(), T::default(), T::default()],
            len: 0,
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        assert!(cap <= BOUNDED_VEC_CAP, "bounded Vec capacity exceeded");
        Self::new()
    }

    pub fn from_elem(elem: T, count: usize) -> Self
    where
        T: Clone,
    {
        assert!(count <= BOUNDED_VEC_CAP, "bounded Vec count exceeded");
        Self {
            buf: [elem.clone(), elem.clone(), elem.clone(), elem],
            len: count,
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(core::mem::take(&mut self.buf[self.len]))
    }

    pub fn swap_remove(&mut self, index: usize) -> T {
        assert!(index < self.len, "swap_remove index out of bounds");
        self.len -= 1;
        let last = core::mem::take(&mut self.buf[self.len]);
        if index == self.len {
            return last;
        }
        core::mem::replace(&mut self.buf[index], last)
    }

    pub fn drain(&mut self, range: RangeFrom<usize>) -> IntoIter<T> {
        let start = range.start;
        assert!(start <= self.len, "drain start out of bounds");
        let mut drained = Self::new();
        let count = self.len - start;
        for i in 0..BOUNDED_VEC_CAP {
            if i < count {
                drained.buf[i] = core::mem::take(&mut self.buf[start + i]);
            }
        }
        drained.len = count;
        self.len = start;
        drained.into_iter()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut write = 0;
        for read in 0..BOUNDED_VEC_CAP {
            if read >= self.len {
                break;
            }
            if keep(&self.buf[read]) {
                if write != read {
                    self.buf[write] = core::mem::take(&mut self.buf[read]);
                }
                write += 1;
            }
        }
        self.len = write;
    }

    pub fn dedup(&mut self)
    where
        T: PartialEq,
    {
        if self.len <= 1 {
            return;
        }
        let mut write = 1;
        for read in 1..BOUNDED_VEC_CAP {
            if read >= self.len {
                break;
            }
            if self.buf[read] != self.buf[write - 1] {
                if write != read {
                    self.buf[write] = core::mem::take(&mut self.buf[read]);
                }
                write += 1;
            }
        }
        self.len = write;
    }
}

impl<T> Vec<T> {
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
        BOUNDED_VEC_CAP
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
        assert!(self.len < BOUNDED_VEC_CAP, "bounded Vec push overflow");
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

    pub fn reserve(&mut self, additional: usize) {
        assert!(
            self.len + additional <= BOUNDED_VEC_CAP,
            "bounded Vec reserve overflow"
        );
    }

    pub fn reserve_exact(&mut self, additional: usize) {
        self.reserve(additional);
    }

    pub fn shrink_to_fit(&mut self) {}

    pub fn resize(&mut self, new_len: usize, value: T)
    where
        T: Clone,
    {
        assert!(new_len <= BOUNDED_VEC_CAP, "bounded Vec resize overflow");
        if new_len > self.len {
            for i in 0..BOUNDED_VEC_CAP {
                if i >= self.len && i < new_len {
                    self.buf[i] = value.clone();
                }
            }
        }
        self.len = new_len;
    }

    pub fn extend_from_slice(&mut self, other: &[T])
    where
        T: Clone,
    {
        let add = other.len();
        assert!(
            self.len + add <= BOUNDED_VEC_CAP,
            "bounded Vec extend_from_slice overflow"
        );
        for i in 0..BOUNDED_VEC_CAP {
            if i < add {
                self.buf[self.len + i] = other[i].clone();
            }
        }
        self.len += add;
    }
}

impl<T> Deref for Vec<T> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T> DerefMut for Vec<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

pub struct IntoIter<T> {
    buf: [T; BOUNDED_VEC_CAP],
    pos: usize,
    len: usize,
}

impl<T: Default> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        if self.pos >= self.len {
            return None;
        }
        let item = core::mem::take(&mut self.buf[self.pos]);
        self.pos += 1;
        Some(item)
    }
}

impl<T: Default> IntoIterator for Vec<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(self) -> IntoIter<T> {
        IntoIter {
            buf: self.buf,
            pos: 0,
            len: self.len,
        }
    }
}

impl<T: Default> FromIterator<T> for Vec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut out = Self::new();
        for item in iter {
            out.push(item);
        }
        out
    }
}

impl<T> Extend<T> for Vec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.push(item);
        }
    }
}

#[macro_export]
macro_rules! bounded_vec_lit {
    () => {
        $crate::bounded_vec::Vec::new()
    };
    ($elem:expr; $n:expr) => {
        $crate::bounded_vec::Vec::from_elem($elem, $n)
    };
    ($($x:expr),+ $(,)?) => {{
        let mut v = $crate::bounded_vec::Vec::new();
        $(v.push($x);)+
        v
    }};
}
