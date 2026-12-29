// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size chunked storage for arrays that grow while a stylesheet is indexed.

#![forbid(unsafe_code)]

use std::ops::Index;

/// Elements per full chunk; a power of two keeps indexing a shift and a mask.
const CHUNK: usize = 256;
const SHIFT: usize = 8;
const MASK: usize = CHUNK - 1;

/// Growable array of fixed-size chunks; full chunks never move when the array grows.
/// The first chunk starts empty so a small list only pays for the elements it holds.
#[derive(Clone, Debug)]
pub struct Chunked<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for Chunked<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Chunked<T> {
    pub const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, value: T) {
        let index = self.len;
        self.len += 1;
        if index & MASK == 0 {
            let chunk = if self.chunks.is_empty() {
                Vec::new()
            } else {
                Vec::with_capacity(CHUNK)
            };
            self.chunks.push(chunk);
        }
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.push(value);
        }
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&T> {
        self.chunks.get(index >> SHIFT)?.get(index & MASK)
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        self.chunks.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> + '_ {
        self.chunks.iter_mut().flatten()
    }

    /// Moves the kept values into new chunks, so that all but the last are full again.
    pub fn retain_mut(&mut self, mut keep: impl FnMut(&mut T) -> bool) {
        for mut value in std::mem::take(self).chunks.into_iter().flatten() {
            if keep(&mut value) {
                self.push(value);
            }
        }
    }

    /// Shrinks only the last chunk; earlier chunks are full and already exact.
    pub fn shrink_to_fit(&mut self) {
        if let Some(last) = self.chunks.last_mut() {
            last.shrink_to_fit();
        }
    }
}

impl<'a, T> IntoIterator for &'a Chunked<T> {
    type Item = &'a T;
    type IntoIter = std::iter::Flatten<std::slice::Iter<'a, Vec<T>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.chunks.iter().flatten()
    }
}

impl<'a, T> IntoIterator for &'a mut Chunked<T> {
    type Item = &'a mut T;
    type IntoIter = std::iter::Flatten<std::slice::IterMut<'a, Vec<T>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.chunks.iter_mut().flatten()
    }
}

impl<T> Index<usize> for Chunked<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: usize) -> &T {
        let Some(value) = self.get(index) else {
            panic!(
                "chunked index {index} out of bounds for length {}",
                self.len
            );
        };
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes_and_gets_across_chunks() {
        let mut items = Chunked::new();
        for value in 0..1_000 {
            items.push(value);
        }
        assert_eq!(items.len(), 1_000);
        for (index, expected) in [(0, 0), (255, 255), (256, 256), (511, 511), (999, 999)] {
            assert_eq!(items.get(index), Some(&expected));
        }
        assert_eq!(items.get(1_000), None);
    }

    #[test]
    fn iterates_in_push_order() {
        let mut items = Chunked::new();
        for value in 0..1_000 {
            items.push(value);
        }
        assert!(items.iter().copied().eq(0..1_000));
        assert!(items.iter_mut().map(|value| *value).eq(0..1_000));
    }

    #[test]
    fn full_chunks_never_move() {
        let mut items = Chunked::new();
        for value in 0..CHUNK {
            items.push(value);
        }
        let first: Vec<*const usize> = items.iter().map(std::ptr::from_ref).collect();
        for value in CHUNK..1_000 {
            items.push(value);
        }
        let after: Vec<*const usize> = items.iter().take(CHUNK).map(std::ptr::from_ref).collect();
        assert_eq!(first, after);
    }

    #[test]
    fn small_lists_do_not_reserve_a_full_chunk() {
        let mut items = Chunked::new();
        for value in 0..5 {
            items.push(value);
        }
        let first = items.chunks.first().expect("first chunk");
        assert!(first.capacity() < CHUNK, "capacity {}", first.capacity());
    }
}
