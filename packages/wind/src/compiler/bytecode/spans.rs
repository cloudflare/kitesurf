// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the instructions of a function are in the source. Only errors ask for it, but as a plain
//! list it takes twice as much memory as the code. The compiler packs it when a function is done.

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

impl SpanTable {
    pub(crate) fn pack_indexed(spans: &[Span]) -> (Self, Box<[Checkpoint]>) {
        Self::pack_indexed_with_hint(spans, crate::heap::cell_table_hint())
    }

    fn pack_indexed_with_hint(spans: &[Span], hint: usize) -> (Self, Box<[Checkpoint]>) {
        let total = spans.len();
        if total == 0 {
            return (Self::default(), Box::default());
        }
        let origin = spans[0].start;
        let mut stack = [0u8; 256];
        let mut stack_len = 0usize;
        let mut spill: Vec<u8> = Vec::new();
        let mut spilled = false;
        let mut index = Vec::new();
        let mut state = Checkpoint::default();
        let mut i = 0usize;
        let mut number = 0usize;
        while i < total {
            if number > 0 && number.is_multiple_of(INDEXED_RUNS) {
                state.byte = if spilled { spill.len() } else { stack_len } as u32;
                index.push(state);
            }
            let span = spans[i];
            let mut j = i + 1;
            while j < total && spans[j] == span {
                j += 1;
            }
            let count = (j - i) as u64;
            let start_here = span.start.wrapping_sub(origin);
            let moved = zigzag(start_here.wrapping_sub(state.start) as i32);
            let short_count = (count - 1).min(MANY_WORDS);
            let head = u64::from(moved) << 2 | short_count;
            let span_len = u64::from(span.end.wrapping_sub(span.start));
            if !spilled && stack_len + 24 > stack.len() {
                spill.reserve(512);
                spill.extend_from_slice(&stack[..stack_len]);
                spilled = true;
            }
            if !spilled {
                write_varint_buf(&mut stack, &mut stack_len, head);
                if short_count == MANY_WORDS {
                    write_varint_buf(&mut stack, &mut stack_len, count);
                }
                write_varint_buf(&mut stack, &mut stack_len, span_len);
            } else {
                write_varint_vec(&mut spill, head);
                if short_count == MANY_WORDS {
                    write_varint_vec(&mut spill, count);
                }
                write_varint_vec(&mut spill, span_len);
            }
            state.start = start_here;
            state.word += count as u32;
            i = j;
            number += 1;
        }
        // Shrink large spilled runs in place once the cell table is promoted, avoiding a copy
        // above the AST while leaving pre-promotion top-level compiles on their compact path.
        let runs = if !spilled {
            Box::from(&stack[..stack_len])
        } else if hint != 0 && spill.capacity() >= LARGE_SPAN_RUNS {
            spill.into_boxed_slice()
        } else {
            spill.as_slice().into()
        };
        (
            Self {
                words: total as u32,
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

#[inline(always)]
fn write_varint_buf(buf: &mut [u8; 256], pos: &mut usize, mut value: u64) {
    if value < 0x80 {
        buf[*pos] = value as u8;
        *pos += 1;
        return;
    }
    while value >= 0x80 {
        buf[*pos] = value as u8 | 0x80;
        *pos += 1;
        value >>= 7;
    }
    buf[*pos] = value as u8;
    *pos += 1;
}

#[inline]
fn write_varint_vec(out: &mut Vec<u8>, mut value: u64) {
    if value < 0x80 {
        out.push(value as u8);
        return;
    }
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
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
