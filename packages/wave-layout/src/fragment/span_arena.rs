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
        let fits = TARGET_BYTES / size_of::<T>();
        1 << (usize::BITS - 1 - fits.leading_zeros())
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

    /// Drop the items from `mark` on. The first chunk stays, for lists that empty and fill often.
    pub(crate) fn truncate(&mut self, mark: usize) {
        while self.len > mark {
            let is_first = self.chunks.len() == 1;
            let Some(chunk) = self.chunks.last_mut() else {
                break;
            };
            let excess = self.len - mark;
            if excess < chunk.data.len() || is_first {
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
        if self.len == 0 {
            *self = Self::default();
            return;
        }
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
    /// The start of a span that holds `first` and then `second`, each a start and a length, or None
    /// if they were not pushed one after the other. A chunk can end between the two. The first is
    /// then copied in front of the second.
    pub(crate) fn join(&mut self, first: (u32, u32), second: (u32, u32)) -> Option<u32> {
        let end = first.0.checked_add(first.1)?;
        let len = first.1 as usize + second.1 as usize;
        if end == second.0 && self.get_opt(first.0, len).is_some() {
            return Some(first.0);
        }
        let index = u32_len(self.chunks.len().checked_sub(1)?);
        let (last, before) = self.chunks.split_last_mut()?;
        let previous = before.last()?;
        let is_whole_chunk = second == (last.base, u32_len(last.data.len()));
        if !is_whole_chunk || end != previous.base + u32_len(previous.data.len()) {
            return None;
        }
        let from = first.0.checked_sub(previous.base)?;
        let copied = previous.data.get(from as usize..)?;
        // A run longer than a chunk gets room to double, so its later parts are not copied again.
        if len > Self::CHUNK_LEN {
            let blocks = (len * 2).div_ceil(Self::CHUNK_LEN);
            last.data
                .reserve_exact(blocks * Self::CHUNK_LEN - last.data.len());
            let first_block = last.base as usize / Self::CHUNK_LEN;
            self.blocks.resize(first_block + blocks, index);
        }
        last.data.splice(0..0, copied.iter().cloned());
        self.len += first.1 as usize;
        Some(last.base)
    }

    /// Where the next item goes if it fits in the last chunk.
    fn end(&self) -> u32 {
        self.chunks
            .last()
            .map_or(0, |chunk| chunk.base + u32_len(chunk.data.len()))
    }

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
            return (self.end(), 0);
        }
        let is_first = self.chunks.len() == 1;
        if let Some(chunk) = self.chunks.last_mut() {
            let before = chunk.data.len();
            let want = before + hint;
            if want <= Self::CHUNK_LEN.max(chunk.data.capacity()) {
                if chunk.data.capacity() < want {
                    let target = if is_first {
                        (chunk.data.capacity().max(FIRST_LEN) * 2)
                            .max(want)
                            .min(Self::CHUNK_LEN)
                    } else {
                        Self::CHUNK_LEN
                    };
                    chunk.data.reserve_exact(target - before);
                }
                let start = chunk.base + u32_len(before);
                fill(&mut chunk.data);
                let added = chunk.data.len() - before;
                self.len += added;
                return (start, u32_len(added));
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
