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
mod tests {
    use super::RangePool;

    const CHUNK: usize = RangePool::<u32>::CHUNK_LEN;

    fn push(pool: &mut RangePool<u32>, first: usize, len: usize) -> usize {
        let values: Vec<u32> = (first..first + len).map(|value| value as u32).collect();
        pool.push_run(values.into_iter())
    }

    #[test]
    fn runs_of_any_length_come_back_whole_and_in_parts() {
        let mut pool = RangePool::default();
        let mut runs = Vec::new();
        let lengths = [
            3,
            0,
            CHUNK - 5,
            4,
            CHUNK,
            1,
            2 * CHUNK,
            2 * CHUNK + 7,
            5,
            0,
            CHUNK - 1,
        ];
        for (index, len) in lengths.into_iter().enumerate() {
            let first = index * 1_000_000;
            runs.push((push(&mut pool, first, len), first, len));
        }
        for &(start, first, len) in &runs {
            let run = pool.get(start..start + len).expect("a run");
            assert!(run
                .iter()
                .enumerate()
                .all(|(at, &value)| value as usize == first + at));
            for at in [0, len / 2, len.saturating_sub(1)] {
                let part = pool.get(start + at..start + len).expect("a part");
                assert_eq!(part, &run[at..]);
            }
        }
        let count: usize = lengths.iter().sum();
        assert_eq!(pool.iter().count(), count);
    }

    #[test]
    fn truncate_returns_to_an_earlier_end() {
        for before in [0, 3, CHUNK, 2 * CHUNK + 7] {
            for after in [1, CHUNK, 3 * CHUNK] {
                let mut pool = RangePool::default();
                let start = push(&mut pool, 7, before);
                let end = pool.end();
                push(&mut pool, 0, after);
                pool.truncate(end);
                assert_eq!(pool.end(), end, "{before} {after}");
                assert_eq!(
                    pool.get(start..start + before).unwrap_or_default().len(),
                    before
                );
                let next = push(&mut pool, 9, 2);
                assert_eq!(pool.get(next..next + 2), Some(&[9, 10][..]));
            }
        }
    }

    #[test]
    fn a_run_grows_in_place_until_something_follows_it() {
        let mut pool = RangePool::default();
        push(&mut pool, 0, CHUNK - 2);
        let mut start = pool.end();
        let mut moves = 0;
        for len in 0..2 * CHUNK + 3 {
            let next = pool.grow_run(start..start + len, len as u32);
            moves += usize::from(next != start);
            start = next;
        }
        assert_eq!(moves, 1);
        let run = pool.get(start..start + 2 * CHUNK + 3).expect("a run");
        assert!(run
            .iter()
            .enumerate()
            .all(|(at, &value)| value as usize == at));
        let other = push(&mut pool, 5, 1);
        let moved = pool.grow_run(start..start + 1, 8);
        assert_eq!(pool.get(moved..moved + 2), Some(&[0, 8][..]));
        assert_eq!(pool.get(other..other + 1), Some(&[5][..]));
    }

    #[test]
    fn a_position_after_the_end_has_no_values() {
        let mut pool = RangePool::<u32>::default();
        assert_eq!(pool.get(0..1), None);
        push(&mut pool, 0, 4);
        assert_eq!(pool.get(2..5), None);
        assert_eq!(pool.get(CHUNK..CHUNK + 1), None);
    }
}
