// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Append-only storage for many short runs of small values. It grows by whole chunks, so a long
//! page never copies what it has and never holds the old and the new buffer at the same time.

use std::mem::size_of;
use std::ops::Range;

/// Runs of `T` in chunks. A run never crosses a chunk, so it is always one slice. Positions count
/// up over all chunks, and a run that does not fit in the current chunk starts the next one.
#[derive(Clone, Debug)]
pub struct RangePool<T> {
    /// A run longer than a chunk has one of its own. Empty chunks after it stand for the rest of
    /// its positions, and no other chunk is empty.
    chunks: Vec<Vec<T>>,
}

impl<T> Default for RangePool<T> {
    fn default() -> Self {
        Self { chunks: Vec::new() }
    }
}

impl<T: Copy> RangePool<T> {
    /// The largest power of two of values that fits in 64 KiB.
    const CHUNK_LEN: usize = 1 << (64 * 1024 / size_of::<T>()).ilog2();

    /// The position after the last run. It counts the unused ends of chunks, so it is not the
    /// number of values.
    pub fn end(&self) -> usize {
        match self.chunks.split_last() {
            Some((last, before)) if !last.is_empty() => before.len() * Self::CHUNK_LEN + last.len(),
            _ => self.chunks.len() * Self::CHUNK_LEN,
        }
    }

    /// Append a run and return where it starts.
    pub fn push_run(&mut self, values: impl ExactSizeIterator<Item = T>) -> usize {
        let len = values.len();
        let end = self.end();
        if len == 0 {
            return end;
        }
        let used = end % Self::CHUNK_LEN;
        if used > 0 && used + len <= Self::CHUNK_LEN {
            if let Some(chunk) = self.chunks.last_mut() {
                chunk.extend(values);
            }
            return end;
        }
        // The first chunk grows with a small page. Later ones get their full size at once.
        let room = if self.chunks.is_empty() {
            len
        } else {
            len.max(Self::CHUNK_LEN)
        };
        let start = self.chunks.len() * Self::CHUNK_LEN;
        let mut chunk = Vec::with_capacity(room);
        chunk.extend(values);
        self.chunks.push(chunk);
        for _ in 1..len.div_ceil(Self::CHUNK_LEN) {
            self.chunks.push(Vec::new());
        }
        start
    }

    /// Add a value to a run and return where the run starts now. It moves if something follows it.
    pub fn grow_run(&mut self, run: Range<usize>, value: T) -> usize {
        let (chunk, offset) = self.locate(run.start);
        let is_last = self.chunks.iter().rposition(|chunk| !chunk.is_empty()) == Some(chunk);
        let chunk_count = self.chunks.len();
        if let Some(values) = self.chunks.get_mut(chunk).filter(|_| is_last) {
            let has_room = values.len() < Self::CHUNK_LEN || offset == 0;
            if has_room && !run.is_empty() && offset + run.len() == values.len() {
                values.push(value);
                if values.len() > (chunk_count - chunk) * Self::CHUNK_LEN {
                    self.chunks.push(Vec::new());
                }
                return run.start;
            }
        }
        let mut moved = Vec::with_capacity(run.len() + 1);
        moved.extend_from_slice(self.get(run).unwrap_or_default());
        moved.push(value);
        self.push_run(moved.into_iter())
    }

    /// The chunk of a position and the place in it.
    #[inline]
    fn locate(&self, at: usize) -> (usize, usize) {
        let (mut chunk, mut offset) = (at / Self::CHUNK_LEN, at % Self::CHUNK_LEN);
        while chunk > 0 && self.chunks.get(chunk).is_some_and(Vec::is_empty) {
            chunk -= 1;
            offset += Self::CHUNK_LEN;
        }
        (chunk, offset)
    }

    /// The values of a run, or of a part of one. `None` if it is not all there. An empty run can
    /// give either `None` or an empty slice.
    #[inline]
    pub fn get(&self, run: Range<usize>) -> Option<&[T]> {
        let len = run.end.checked_sub(run.start)?;
        let (chunk, offset) = self.locate(run.start);
        self.chunks
            .get(chunk)?
            .get(offset..offset.checked_add(len)?)
    }

    #[inline]
    pub fn get_mut(&mut self, run: Range<usize>) -> Option<&mut [T]> {
        let len = run.end.checked_sub(run.start)?;
        let (chunk, offset) = self.locate(run.start);
        self.chunks
            .get_mut(chunk)?
            .get_mut(offset..offset.checked_add(len)?)
    }

    /// Drop every run from `end` on, which is an earlier answer of [`Self::end`].
    pub fn truncate(&mut self, end: usize) {
        let (chunk, offset) = (end / Self::CHUNK_LEN, end % Self::CHUNK_LEN);
        self.chunks.truncate(chunk + usize::from(offset > 0));
        if offset > 0 {
            if let Some(last) = self.chunks.get_mut(chunk) {
                last.truncate(offset);
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.chunks.iter_mut().flatten()
    }

    /// Bytes that the chunks take, used or not.
    pub fn bytes(&self) -> usize {
        self.chunks
            .iter()
            .map(|chunk| chunk.capacity() * size_of::<T>())
            .sum()
    }
}

#[cfg(test)]
mod tests;
