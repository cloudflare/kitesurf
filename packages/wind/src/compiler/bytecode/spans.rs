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
const INLINE_RUN_BYTES: usize = 256;

/// The spans of all code words. Neighbours with the same span are one run, which is stored as
/// the number of its words, the distance from the start of the run before, and its length.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanTable {
    pub(crate) words: u32,
    /// All starts count from here, so the spans of a function that was compiled on its own can
    /// be moved to their place in the script without decoding them.
    pub(crate) origin: u32,
    pub(crate) runs: Box<[u8]>,
    pub(crate) index: Box<[Checkpoint]>,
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
    pub(crate) fn pack(spans: &[Span]) -> Self {
        if spans.is_empty() {
            return Self::default();
        }
        let origin = spans[0].start;
        let mut runs = RunBytes {
            inline: [0; INLINE_RUN_BYTES],
            len: 0,
            heap: Vec::new(),
        };
        let mut index = Vec::new();
        let mut state = Checkpoint::default();
        let (mut at, mut number) = (0usize, 0usize);
        while at < spans.len() {
            let span = spans[at];
            let mut next = at + 1;
            while next < spans.len() && spans[next] == span {
                next += 1;
            }
            if number > 0 && number.is_multiple_of(INDEXED_RUNS) {
                state.byte = runs.len as u32;
                index.push(state);
            }
            let start_here = span.start.wrapping_sub(origin);
            let count = (next - at) as u64;
            let moved = zigzag(start_here.wrapping_sub(state.start) as i32);
            let short_count = (count - 1).min(MANY_WORDS);
            write_number(&mut runs, u64::from(moved) << 2 | short_count);
            if short_count == MANY_WORDS {
                write_number(&mut runs, count);
            }
            write_number(&mut runs, u64::from(span.end.wrapping_sub(span.start)));
            state.start = start_here;
            state.word += count as u32;
            at = next;
            number += 1;
        }
        let bytes: Box<[u8]> = if runs.heap.is_empty() {
            runs.inline[..runs.len].into()
        } else {
            runs.heap.into_boxed_slice()
        };
        Self {
            words: spans.len() as u32,
            origin,
            runs: bytes,
            index: index.into(),
        }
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
    pub(crate) fn verify(&self) -> Result<(), &'static str> {
        let runs = &self.runs;
        let mut pos = 0usize;
        let mut remaining = self.len();
        while remaining > 0 {
            let head = read_varint(runs, &mut pos).ok_or("invalid span runs")?;
            let count = match head & MANY_WORDS {
                MANY_WORDS => read_varint(runs, &mut pos).ok_or("invalid span runs")?,
                fewer => fewer + 1,
            };
            if count == 0 || count > remaining as u64 {
                return Err("invalid span runs");
            }
            read_varint(runs, &mut pos).ok_or("invalid span runs")?;
            remaining -= count as usize;
        }
        if pos != runs.len() {
            return Err("trailing span run bytes");
        }
        if self.index.len() > self.len() / INDEXED_RUNS {
            return Err("too many span checkpoints");
        }
        let (mut word, mut byte) = (0u32, 0u32);
        for checkpoint in &self.index {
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
        self.runs.len() + core::mem::size_of_val(&*self.index)
    }

    /// Returns the span of the code word at `word`.
    pub fn get(&self, word: usize) -> Option<Span> {
        (word < self.len()).then(|| self.reader_near(word).at(word))
    }

    /// For looking up one word after the other.
    /// Unlike `get`, this does not start over each time.
    pub(crate) fn reader(&self) -> SpanReader<'_> {
        self.reader_from(Checkpoint::default())
    }

    fn reader_near(&self, word: usize) -> SpanReader<'_> {
        let index = &self.index;
        let after = index.partition_point(|checkpoint| checkpoint.word as usize <= word);
        let before = after.checked_sub(1).map(|at| index[at]);
        self.reader_from(before.unwrap_or_default())
    }

    fn reader_from(&self, from: Checkpoint) -> SpanReader<'_> {
        SpanReader {
            table: self,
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
            *self = self.table.reader_near(word);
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

    #[inline(always)]
    fn read_number(&mut self) -> Option<u64> {
        read_varint(&self.table.runs, &mut self.next)
    }
}

/// A run's head, count and length are varints. Nearly all are one to three bytes.
#[inline(always)]
fn read_varint(runs: &[u8], pos: &mut usize) -> Option<u64> {
    let byte = *runs.get(*pos)?;
    *pos += 1;
    if byte < 0x80 {
        return Some(u64::from(byte));
    }
    let mut value = u64::from(byte & 0x7F);
    let mut next = *runs.get(*pos)?;
    *pos += 1;
    value |= u64::from(next & 0x7F) << 7;
    if next < 0x80 {
        return Some(value);
    }
    next = *runs.get(*pos)?;
    *pos += 1;
    value |= u64::from(next & 0x7F) << 14;
    if next < 0x80 {
        return Some(value);
    }
    read_varint_slow(runs, pos, value, 21)
}

#[cold]
#[inline(never)]
fn read_varint_slow(runs: &[u8], pos: &mut usize, mut value: u64, mut shift: u32) -> Option<u64> {
    while shift < 64 {
        let byte = *runs.get(*pos)?;
        *pos += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte < 0x80 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

/// Run bytes that stay on the stack while they fit, then move to the heap.
struct RunBytes {
    inline: [u8; INLINE_RUN_BYTES],
    len: usize,
    heap: Vec<u8>,
}

impl RunBytes {
    #[inline]
    fn push(&mut self, byte: u8) {
        if self.len < INLINE_RUN_BYTES {
            self.inline[self.len] = byte;
        } else {
            if self.heap.is_empty() {
                self.heap.extend_from_slice(&self.inline);
            }
            self.heap.push(byte);
        }
        self.len += 1;
    }
}

/// Seven bits per byte, the lowest first. Nearly all distances and lengths in a function are
/// small, so a run takes two or three bytes.
#[inline]
fn write_number(out: &mut RunBytes, value: u64) {
    if value < 0x80 {
        out.push(value as u8);
    } else if value < 0x4000 {
        out.push(value as u8 | 0x80);
        out.push((value >> 7) as u8);
    } else if value < 0x20_0000 {
        out.push(value as u8 | 0x80);
        out.push((value >> 7) as u8 | 0x80);
        out.push((value >> 14) as u8);
    } else {
        write_number_slow(out, value);
    }
}

#[cold]
fn write_number_slow(out: &mut RunBytes, mut value: u64) {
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
