// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::fmt;
use std::mem::size_of;
use std::ops::{Index, Range};

const TARGET_BYTES: usize = 64 * 1024;
const FIRST_LEN: usize = 16;

fn u32_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

#[derive(Debug)]
struct Chunk<T> {
    base: u32,
    data: Vec<T>,
}

#[derive(Debug)]
pub(crate) struct SpanArena<T> {
    blocks: Vec<u32>,
    chunks: Vec<Chunk<T>>,
    len: usize,
}

impl<T> Default for SpanArena<T> {
    fn default() -> Self {
        Self {
            blocks: Vec::new(),
            chunks: Vec::new(),
            len: 0,
        }
    }
}

impl<T> SpanArena<T> {
    const CHUNK_LEN: usize = {
        let raw = TARGET_BYTES / size_of::<T>().max(1);
        if raw <= 1 {
            1
        } else {
            1 << (usize::BITS - 1 - raw.leading_zeros())
        }
    };

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn get_opt(&self, start: u32, len: usize) -> Option<&[T]> {
        let block = (start as usize) / Self::CHUNK_LEN;
        let index = *self.blocks.get(block)? as usize;
        let chunk = self.chunks.get(index)?;
        let offset = start as usize - chunk.base as usize;
        chunk.data.get(offset..offset.checked_add(len)?)
    }

    pub(crate) fn get(&self, start: u32, len: usize) -> &[T] {
        self.get_opt(start, len).unwrap_or(&[])
    }

    pub(crate) fn get_mut(&mut self, start: u32, len: usize) -> Option<&mut [T]> {
        let block = (start as usize) / Self::CHUNK_LEN;
        let index = *self.blocks.get(block)? as usize;
        let chunk = self.chunks.get_mut(index)?;
        let offset = start as usize - chunk.base as usize;
        chunk.data.get_mut(offset..offset.checked_add(len)?)
    }

    pub(crate) fn truncate(&mut self, mark: usize) {
        while self.len > mark {
            let Some(chunk) = self.chunks.last_mut() else {
                break;
            };
            let excess = self.len - mark;
            if excess < chunk.data.len() {
                chunk.data.truncate(chunk.data.len() - excess);
                self.len = mark;
                break;
            }
            self.len -= chunk.data.len();
            self.blocks
                .truncate((chunk.base as usize) / Self::CHUNK_LEN);
            self.chunks.pop();
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flat_map(|chunk| chunk.data.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.chunks
            .iter_mut()
            .flat_map(|chunk| chunk.data.iter_mut())
    }

    pub(crate) fn bytes_used(&self) -> usize {
        self.len * size_of::<T>()
    }

    pub(crate) fn bytes_held(&self) -> usize {
        let data: usize = self
            .chunks
            .iter()
            .map(|c| c.data.capacity() * size_of::<T>())
            .sum();
        data + self.blocks.capacity() * 4 + self.chunks.capacity() * size_of::<Chunk<T>>()
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.chunks.shrink_to_fit();
        self.blocks.shrink_to_fit();
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.data.shrink_to_fit();
        }
    }

    pub(crate) fn view(&self) -> SpanView<'_, T> {
        SpanView { arena: self }
    }

    #[cfg(test)]
    pub(crate) fn chunk_bytes(&self) -> Vec<usize> {
        self.chunks
            .iter()
            .map(|c| c.data.capacity() * size_of::<T>())
            .collect()
    }
}

impl<T: Clone> SpanArena<T> {
    pub(crate) fn push_span(&mut self, items: &[T]) -> u32 {
        self.push_span_with(items.len(), |out| out.extend_from_slice(items))
            .0
    }

    pub(crate) fn push_span_with(
        &mut self,
        hint: usize,
        fill: impl FnOnce(&mut Vec<T>),
    ) -> (u32, u32) {
        if hint == 0 {
            return (u32_len(self.len), 0);
        }
        if hint <= Self::CHUNK_LEN {
            let first = self.chunks.len() == 1;
            if let Some(chunk) = self.chunks.last_mut() {
                if chunk.data.len() + hint <= Self::CHUNK_LEN {
                    let want = chunk.data.len() + hint;
                    if chunk.data.capacity() < want {
                        let target = if first {
                            (chunk.data.capacity().max(FIRST_LEN) * 2)
                                .max(want)
                                .min(Self::CHUNK_LEN)
                        } else {
                            Self::CHUNK_LEN
                        };
                        chunk.data.reserve_exact(target - chunk.data.len());
                    }
                    let start = chunk.base + u32_len(chunk.data.len());
                    let before = chunk.data.len();
                    fill(&mut chunk.data);
                    let added = chunk.data.len() - before;
                    self.len += added;
                    return (start, u32_len(added));
                }
            }
        }
        let block = self.blocks.len();
        let base = u32_len(block.saturating_mul(Self::CHUNK_LEN));
        let blocks = hint.div_ceil(Self::CHUNK_LEN).max(1);
        let capacity = if hint > Self::CHUNK_LEN {
            hint
        } else if self.chunks.is_empty() {
            FIRST_LEN.min(Self::CHUNK_LEN)
        } else {
            Self::CHUNK_LEN
        };
        let index = u32_len(self.chunks.len());
        self.blocks.extend(std::iter::repeat(index).take(blocks));
        self.chunks.push(Chunk {
            base,
            data: Vec::with_capacity(capacity),
        });
        let chunk = self.chunks.last_mut().expect("just pushed");
        let before = chunk.data.len();
        fill(&mut chunk.data);
        let added = chunk.data.len() - before;
        self.len += added;
        (base, u32_len(added))
    }
}

#[derive(Clone, Copy)]
pub struct SpanView<'a, T> {
    arena: &'a SpanArena<T>,
}

impl<'a, T> SpanView<'a, T> {
    pub fn len(self) -> usize {
        self.arena.len()
    }

    pub fn is_empty(self) -> bool {
        self.arena.len == 0
    }

    pub fn get(self, range: Range<usize>) -> Option<&'a [T]> {
        let start = u32::try_from(range.start).ok()?;
        self.arena
            .get_opt(start, range.end.checked_sub(range.start)?)
    }
}

impl<T> Index<usize> for SpanView<'_, T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        self.arena
            .get_opt(u32_len(index), 1)
            .and_then(|span| span.first())
            .expect("span index")
    }
}

impl<T> Index<Range<usize>> for SpanView<'_, T> {
    type Output = [T];

    fn index(&self, range: Range<usize>) -> &[T] {
        assert!(range.end >= range.start, "span range");
        let start = u32::try_from(range.start).expect("span start");
        self.arena.get(start, range.end - range.start)
    }
}

impl<T: fmt::Debug> fmt::Debug for SpanView<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.arena.iter()).finish()
    }
}
