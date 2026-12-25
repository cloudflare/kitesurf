// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the instructions of a function are in the source. Only errors ask for it, but as a plain
//! list it takes twice as much memory as the code. The compiler packs it when a function is done.

use smallvec::SmallVec;

use crate::error::Span;

/// A search decodes at most this many runs. Most functions have fewer, and need no index.
/// For the others it takes about two percent of the table.
const INDEXED_RUNS: usize = 256;
/// Fits in the two low bits of the first number of a run.
/// The real count follows then.
const MANY_WORDS: u64 = 3;
const LARGE_SPAN_RUNS: usize = 256 * 1024;

/// The spans of all code words. Neighbours with the same span are one run, which is stored as
/// the number of its words, the distance from the start of the run before, and its length.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanTable {
    pub(crate) words: u32,
    /// All starts count from here, so the spans of a function that was compiled on its own can
    /// be moved to their place in the script without decoding them.
    pub(crate) origin: u32,
    pub(crate) runs: Box<[u8]>,
}

/// The state of a reader that has not decoded the run at `byte` yet.
/// `word` is the first word of that run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    pub(crate) word: u32,
    pub(crate) byte: u32,
    pub(crate) start: u32,
}

/// The destination of packed span runs: either a pooled `Vec` or the small-vector scratch.
trait RunBytes {
    fn byte_len(&self) -> usize;
    fn append(&mut self, bytes: &[u8]);
}

impl RunBytes for Vec<u8> {
    fn byte_len(&self) -> usize {
        self.len()
    }

    fn append(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

impl RunBytes for SmallVec<[u8; 256]> {
    fn byte_len(&self) -> usize {
        self.len()
    }

    fn append(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

impl SpanTable {
    pub(crate) fn pack_indexed(spans: &[Span]) -> (Self, Box<[Checkpoint]>) {
        Self::pack_indexed_with_hint(spans, crate::heap::cell_table_hint())
    }

    pub(crate) fn pack_indexed_into(
        spans: &[Span],
        runs: &mut Vec<u8>,
        index: &mut Vec<Checkpoint>,
    ) -> (Self, Box<[Checkpoint]>) {
        runs.clear();
        index.clear();
        let (words, origin) = pack_runs(spans, runs, index);
        (
            Self {
                words,
                origin,
                runs: runs.as_slice().into(),
            },
            index.as_slice().into(),
        )
    }

    fn pack_indexed_with_hint(spans: &[Span], hint: usize) -> (Self, Box<[Checkpoint]>) {
        let mut runs: SmallVec<[u8; 256]> = SmallVec::new();
        let mut index = Vec::new();
        let (words, origin) = pack_runs(spans, &mut runs, &mut index);
        // Shrink large spilled runs in place once the cell table is promoted, avoiding a copy
        // above the AST while leaving pre-promotion top-level compiles on their compact path.
        let runs = if hint != 0 && runs.spilled() && runs.capacity() >= LARGE_SPAN_RUNS {
            runs.into_vec().into_boxed_slice()
        } else {
            runs.as_slice().into()
        };
        (
            Self {
                words,
                origin,
                runs,
            },
            index.into(),
        )
    }

    #[cfg(test)]
    pub(crate) fn pack(spans: &[Span]) -> Self {
        Self::pack_indexed(spans).0
    }

    #[cfg(test)]
    pub(crate) fn pack_with_hint(spans: &[Span], hint: usize) -> Self {
        Self::pack_indexed_with_hint(spans, hint).0
    }

    #[cfg(test)]
    pub(crate) fn verify(&self) -> Result<(), &'static str> {
        self.verify_indexed(&[])
    }

    /// The list that `pack` was given.
    /// Whoever adds or removes code words changes it and packs it again.
    pub(crate) fn unpack(&self) -> Vec<Span> {
        let mut spans = Vec::with_capacity(self.len());
        let mut reader = self.reader();
        let mut remaining = self.len();
        while remaining > 0 {
            let Some(count) = reader.step_limited(remaining) else {
                break;
            };
            spans.extend(core::iter::repeat_n(reader.span(), count));
            remaining -= count;
        }
        spans
    }

    /// Checks the runs and checkpoints before anything unpacks or searches them.
    pub(crate) fn verify_indexed(&self, index: &[Checkpoint]) -> Result<(), &'static str> {
        let mut reader = self.reader();
        let mut remaining = self.len();
        while remaining > 0 {
            let Some(count) = reader.step_limited(remaining) else {
                return Err("invalid span runs");
            };
            remaining -= count;
        }
        if reader.next != self.runs.len() {
            return Err("trailing span run bytes");
        }
        if index.len() > self.len() / INDEXED_RUNS {
            return Err("too many span checkpoints");
        }
        let (mut word, mut byte) = (0u32, 0u32);
        for checkpoint in index {
            if checkpoint.word as usize > self.len()
                || checkpoint.byte as usize >= self.runs.len()
                || checkpoint.word < word
                || checkpoint.byte < byte
            {
                return Err("invalid span checkpoint");
            }
            (word, byte) = (checkpoint.word, checkpoint.byte);
        }
        Ok(())
    }

    /// Returns the number of code words that have a span.
    pub fn len(&self) -> usize {
        self.words as usize
    }

    /// Returns `true` when no code word has a span.
    pub fn is_empty(&self) -> bool {
        self.words == 0
    }

    /// Returns the memory that the table owns.
    pub fn bytes(&self) -> usize {
        self.runs.len()
    }

    /// Returns the span of the code word at `word`.
    pub fn get(&self, word: usize) -> Option<Span> {
        self.get_indexed(&[], word)
    }

    pub(crate) fn get_indexed(&self, index: &[Checkpoint], word: usize) -> Option<Span> {
        (word < self.len()).then(|| self.reader_near(index, word).at(word))
    }

    /// For looking up one word after the other.
    /// Unlike `get`, this does not start over each time.
    pub(crate) fn reader(&self) -> SpanReader<'_> {
        self.reader_from(&[], Checkpoint::default())
    }

    fn reader_near<'a>(&'a self, index: &'a [Checkpoint], word: usize) -> SpanReader<'a> {
        let after = index.partition_point(|checkpoint| checkpoint.word as usize <= word);
        let before = after.checked_sub(1).map(|at| index[at]);
        self.reader_from(index, before.unwrap_or_default())
    }

    fn reader_from<'a>(&'a self, index: &'a [Checkpoint], from: Checkpoint) -> SpanReader<'a> {
        SpanReader {
            table: self,
            index,
            next: from.byte as usize,
            first: from.word as usize,
            end: from.word as usize,
            start: from.start,
            length: 0,
        }
    }

    /// Moves all spans by `delta`. Returns false, and changes nothing, when one of them would not
    /// fit into 32 bits any more.
    pub(crate) fn shift(&mut self, delta: i64) -> bool {
        let fits = |position: u32| u32::try_from(i64::from(position) + delta).is_ok();
        let mut reader = self.reader();
        while reader.step().is_some() {
            let span = reader.span();
            if !fits(span.start) || !fits(span.end) {
                return false;
            }
        }
        self.origin = self.origin.wrapping_add(delta as u32);
        true
    }
}

/// Decodes one run after the other. A copy can look ahead while the original stays behind.
/// Bytes that make no sense end the table early.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpanReader<'a> {
    table: &'a SpanTable,
    index: &'a [Checkpoint],
    next: usize,
    first: usize,
    end: usize,
    start: u32,
    length: u32,
}

impl SpanReader<'_> {
    /// Returns the span of the code word at `word`, or an empty one behind the end.
    /// Going back is possible, but it costs a search.
    pub(crate) fn at(&mut self, word: usize) -> Span {
        if word < self.first {
            *self = self.table.reader_near(self.index, word);
        }
        while word >= self.end {
            if self.step().is_none() {
                return Span::default();
            }
        }
        self.span()
    }

    fn span(&self) -> Span {
        let start = self.table.origin.wrapping_add(self.start);
        Span::new(start, start.wrapping_add(self.length))
    }

    /// Goes to the next run and returns the number of its words.
    fn step(&mut self) -> Option<usize> {
        let head = self.read_number()?;
        let count = match head & MANY_WORDS {
            MANY_WORDS => self.read_number()?,
            fewer => fewer + 1,
        };
        self.length = self.read_number()? as u32;
        self.start = self.start.wrapping_add(unzigzag((head >> 2) as u32));
        self.first = self.end;
        self.end += count as usize;
        Some(count as usize)
    }

    /// Like `step`, but refuses a run that is empty or longer than `max`.
    fn step_limited(&mut self, max: usize) -> Option<usize> {
        let head = self.read_number()?;
        let count = match head & MANY_WORDS {
            MANY_WORDS => self.read_number()?,
            fewer => fewer + 1,
        };
        if count == 0 || count > max as u64 {
            return None;
        }
        let count = count as usize;
        self.length = self.read_number()? as u32;
        self.start = self.start.wrapping_add(unzigzag((head >> 2) as u32));
        self.first = self.end;
        self.end = self.end.checked_add(count)?;
        Some(count)
    }

    fn read_number(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = *self.table.runs.get(self.next)?;
            self.next += 1;
            value |= u64::from(byte & 0x7F) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
}

/// Packs the runs into `runs` and the checkpoints into `index`, returning the word count and
/// origin. Every run encodes into a 24-byte stack buffer before one copy to the destination.
fn pack_runs<R: RunBytes>(
    spans: &[Span],
    runs: &mut R,
    index: &mut Vec<Checkpoint>,
) -> (u32, u32) {
    let origin = spans.first().map_or(0, |span| span.start);
    let mut state = Checkpoint::default();
    for (number, run) in spans.chunk_by(|left, right| left == right).enumerate() {
        if number > 0 && number.is_multiple_of(INDEXED_RUNS) {
            state.byte = runs.byte_len() as u32;
            index.push(state);
        }
        let Span { start, end } = run[0];
        let start_here = start.wrapping_sub(origin);
        let count = run.len() as u64;
        let moved = zigzag(start_here.wrapping_sub(state.start) as i32);
        let short_count = (count - 1).min(MANY_WORDS);
        let mut buf = [0u8; 24];
        let mut pos = write_number(&mut buf, 0, u64::from(moved) << 2 | short_count);
        if short_count == MANY_WORDS {
            pos = write_number(&mut buf, pos, count);
        }
        pos = write_number(&mut buf, pos, u64::from(end.wrapping_sub(start)));
        runs.append(&buf[..pos]);
        state.start = start_here;
        state.word += count as u32;
    }
    (spans.len() as u32, origin)
}

/// Seven bits per byte, the lowest first. Nearly all distances and lengths in a function are
/// small, so a run takes two or three bytes.
#[inline]
fn write_number(out: &mut [u8], mut pos: usize, mut value: u64) -> usize {
    if value < 0x80 {
        out[pos] = value as u8;
        return pos + 1;
    }
    while value >= 0x80 {
        out[pos] = value as u8 | 0x80;
        pos += 1;
        value >>= 7;
    }
    out[pos] = value as u8;
    pos + 1
}

/// Small numbers of either sign become small numbers without one. The start of a call comes
/// after its arguments, so every other distance is negative.
fn zigzag(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

fn unzigzag(value: u32) -> u32 {
    (value >> 1) ^ (value & 1).wrapping_neg()
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
