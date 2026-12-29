// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the instructions of a function are in the source. Only errors ask for it, but as a plain
//! list it takes twice as much memory as the code. The compiler packs it when a function is done.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::error::Span;

/// A search decodes at most this many runs. Most functions have fewer, and need no index.
/// For the others it takes about two percent of the table.
const INDEXED_RUNS: usize = 256;
/// Fits in the two low bits of the first number of a run.
/// The real count follows then.
const MANY_WORDS: u64 = 3;
const LARGE_SPAN_RUNS: usize = 256 * 1024;
const SPANS_UNDER_1G: u32 = 1 << 31;
const MAX_UNDER_1G: u32 = 1 << 30;
const MAX_FAST_SHIFT: i64 = 0xC000_0000;

/// The spans of all code words. Neighbours with the same span are one run, which is stored as
/// the number of its words, the distance from the start of the run before, and its length.
#[derive(Clone, Debug, Default)]
pub struct SpanTable {
    pub(crate) words: u32,
    /// All starts count from here, so the spans of a function that was compiled on its own can
    /// be moved to their place in the script without decoding them.
    pub(crate) origin: u32,
    pub(crate) runs: Box<[u8]>,
}

impl PartialEq for SpanTable {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.origin == other.origin && self.runs == other.runs
    }
}

impl Eq for SpanTable {}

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
        Self::pack_indexed_with_hint(spans, crate::platform::cell_table_addr())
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
        let mut over_1g = false;
        while i < total {
            if number > 0 && number.is_multiple_of(INDEXED_RUNS) {
                state.byte = if spilled { spill.len() } else { stack_len } as u32;
                index.push(state);
            }
            let span = spans[i];
            over_1g |= (span.start | span.end) >= MAX_UNDER_1G;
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
                words: if !over_1g && total < SPANS_UNDER_1G as usize {
                    total as u32 | SPANS_UNDER_1G
                } else {
                    total as u32
                },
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
        (self.words & !SPANS_UNDER_1G) as usize
    }

    /// Returns `true` when no code word has a span.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        if delta == 0 {
            return true;
        }
        if self.is_empty() {
            self.origin = self.origin.wrapping_add(delta as u32);
            return true;
        }
        if self.words & SPANS_UNDER_1G != 0 && (0..=MAX_FAST_SHIFT).contains(&delta) {
            self.origin = self.origin.wrapping_add(delta as u32);
            self.words &= !SPANS_UNDER_1G;
            return true;
        }
        let fits = |position: u32| u32::try_from(i64::from(position) + delta).is_ok();
        let mut reader = self.reader();
        while reader.step().is_some() {
            let span = reader.span();
            if !fits(span.start) || !fits(span.end) {
                return false;
            }
        }
        self.origin = self.origin.wrapping_add(delta as u32);
        self.words &= !SPANS_UNDER_1G;
        true
    }
}

// Streams run-length-encoded spans during emission instead of buffering one 8-byte Span
// per bytecode word, avoiding multi-MiB temporary Vec<Span> growth on large functions.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpanWriter {
    words: u32,
    origin: u32,
    runs: Vec<u8>,
    index: Vec<Checkpoint>,
    state: Checkpoint,
    run_count: usize,
    cur_span: Span,
    cur_len: u32,
    over_1g: bool,
}

impl SpanWriter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_capacity(run_bytes: usize) -> Self {
        Self {
            runs: Vec::with_capacity(run_bytes),
            ..Self::default()
        }
    }

    pub(crate) fn try_with_capacity(run_bytes: usize) -> Option<Self> {
        let mut runs = Vec::new();
        runs.try_reserve_exact(run_bytes).ok()?;
        Some(Self {
            runs,
            ..Self::default()
        })
    }

    #[inline]
    pub(crate) fn runs_ptr(&self) -> usize {
        self.runs.as_ptr() as usize
    }

    #[inline]
    pub(crate) fn runs_capacity(&self) -> usize {
        self.runs.capacity()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        (self.words + self.cur_len) as usize
    }

    pub(crate) fn clear(&mut self) {
        self.words = 0;
        self.origin = 0;
        self.runs.clear();
        self.index.clear();
        self.state = Checkpoint::default();
        self.run_count = 0;
        self.cur_span = Span::default();
        self.cur_len = 0;
        self.over_1g = false;
    }

    pub(crate) fn release_large(&mut self, max_bytes: usize) {
        if self.runs.capacity() >= max_bytes {
            self.runs = Vec::new();
            self.index = Vec::new();
        }
        self.clear();
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, span: Span) {
        if self.cur_len != 0 && self.cur_span == span {
            self.cur_len += 1;
            return;
        }
        self.push_run(span, 1);
    }

    #[inline]
    pub(crate) fn push_n(&mut self, span: Span, count: usize) {
        let Ok(count) = u32::try_from(count) else {
            return;
        };
        if count == 0 {
            return;
        }
        if self.cur_len != 0
            && self.cur_span == span
            && let Some(next) = self.cur_len.checked_add(count)
        {
            self.cur_len = next;
            return;
        }
        self.push_run(span, count);
    }

    #[inline]
    pub(crate) fn resize(&mut self, new_len: usize, span: Span) {
        let extra = new_len.saturating_sub(self.len());
        self.push_n(span, extra);
    }

    #[inline(never)]
    fn push_run(&mut self, span: Span, count: u32) {
        self.over_1g |= (span.start | span.end) >= MAX_UNDER_1G;
        if self.cur_len == 0 && self.words == 0 {
            self.origin = span.start;
        } else {
            self.flush_cur_inline();
        }
        self.cur_span = span;
        self.cur_len = count;
    }

    #[inline(always)]
    fn flush_cur_inline(&mut self) {
        if self.cur_len == 0 {
            return;
        }
        if self.run_count > 0 && (self.run_count & (INDEXED_RUNS - 1)) == 0 {
            self.state.byte = self.runs.len() as u32;
            self.index.push(self.state);
        }
        let span = self.cur_span;
        let count = self.cur_len;
        let start_here = span.start.wrapping_sub(self.origin);
        let moved = zigzag(start_here.wrapping_sub(self.state.start) as i32);
        let span_len = span.end.wrapping_sub(span.start);
        if count <= 3 && moved < 32 && span_len < 128 {
            if self.runs.capacity() == 0 {
                self.runs.reserve(64);
            }
            self.runs
                .extend_from_slice(&[((moved << 2) | (count - 1)) as u8, span_len as u8]);
        } else {
            let count = u64::from(count);
            let short_count = (count - 1).min(MANY_WORDS);
            let head = (u64::from(moved) << 2) | short_count;
            let span_len = u64::from(span_len);
            write_varint_vec(&mut self.runs, head);
            if short_count == MANY_WORDS {
                write_varint_vec(&mut self.runs, count);
            }
            write_varint_vec(&mut self.runs, span_len);
        }
        self.state.start = start_here;
        self.state.word += self.cur_len;
        self.words += self.cur_len;
        self.run_count += 1;
        self.cur_len = 0;
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn insert(&mut self, at: usize, span: Span) {
        self.flush_cur_inline();
        let table = SpanTable {
            words: self.words,
            origin: self.origin,
            runs: self.runs.as_slice().into(),
        };
        let mut spans = table.unpack();
        let at = at.min(spans.len());
        spans.insert(at, span);
        self.clear();
        for item in spans {
            self.push(item);
        }
    }

    pub(crate) fn finish(&mut self, in_place: bool) -> (SpanTable, Box<[Checkpoint]>) {
        self.flush_cur_inline();
        if self.words == 0 {
            self.clear();
            return (SpanTable::default(), Box::default());
        }
        let words = if !self.over_1g && self.words < SPANS_UNDER_1G {
            self.words | SPANS_UNDER_1G
        } else {
            self.words
        };
        let origin = self.origin;
        let runs = if in_place {
            core::mem::take(&mut self.runs).into_boxed_slice()
        } else {
            self.runs.as_slice().into()
        };
        let index = if in_place {
            core::mem::take(&mut self.index).into_boxed_slice()
        } else {
            self.index.as_slice().into()
        };
        self.clear();
        (
            SpanTable {
                words,
                origin,
                runs,
            },
            index,
        )
    }

    pub(crate) fn take_table(&mut self) -> SpanTable {
        self.flush_cur_inline();
        let table = SpanTable {
            words: self.words,
            origin: self.origin,
            runs: core::mem::take(&mut self.runs).into_boxed_slice(),
        };
        self.clear();
        table
    }

    #[cfg(test)]
    pub(crate) fn from_slice(spans: &[Span]) -> Self {
        let mut out = Self::new();
        for &span in spans {
            out.push(span);
        }
        out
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

    pub(crate) fn span(&self) -> Span {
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
        let count = usize::try_from(count).ok()?;
        let length = u32::try_from(self.read_number()?).ok()?;
        self.length = length;
        self.start = self.start.wrapping_add(unzigzag((head >> 2) as u32));
        self.first = self.end;
        self.end = self.end.checked_add(count)?;
        Some(count)
    }

    /// Like `step`, but refuses a run that is empty or longer than `max`.
    pub(crate) fn step_limited(&mut self, max: usize) -> Option<usize> {
        let head = self.read_number()?;
        let count = match head & MANY_WORDS {
            MANY_WORDS => self.read_number()?,
            fewer => fewer + 1,
        };
        if count == 0 || count > max as u64 {
            return None;
        }
        let count = count as usize;
        self.length = u32::try_from(self.read_number()?).ok()?;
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
fn write_varint_buf(buf: &mut [u8], pos: &mut usize, mut value: u64) {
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
