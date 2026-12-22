// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout of a stored script. Everything is a little-endian 32-bit word except the text at
//! the end. The sections follow each other in the order of `Layout`, so the header only counts.

use crate::error::Span;

/// A digest of a source text.
pub type SourceHash = [u8; 32];

/// The text of a classic script. The embedder has the digest from its cache, so Wind does not
/// spend time on one for each page. A file is only used for the digest it was written with.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub text: &'a str,
    pub hash: SourceHash,
}

/// Names the Wind sources that this engine was built from, because bytecode fits only those. It
/// belongs in the storage key next to the digest of the source. A build that does not set it has
/// all zeros here and refuses every file.
pub const BUILD: [u8; 32] = match option_env!("WIND_BUILD_ID") {
    Some(id) => parse_hex(id.as_bytes()),
    None => [0; 32],
};

const fn parse_hex(text: &[u8]) -> [u8; 32] {
    assert!(text.len() == 64, "WIND_BUILD_ID has to be 64 hex digits");
    let mut out = [0u8; 32];
    let mut index = 0;
    while index < 64 {
        let digit = match text[index] {
            byte @ b'0'..=b'9' => byte - b'0',
            byte @ b'a'..=b'f' => byte - b'a' + 10,
            _ => panic!("WIND_BUILD_ID has to be lowercase hex"),
        };
        out[index / 2] |= digit << (4 * (1 - index % 2));
        index += 1;
    }
    out
}

const MAGIC: u32 = u32::from_le_bytes(*b"WSF1");
pub(super) const HEADER_WORDS: usize = 28;

/// How many of everything a file holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) source_len: u32,
    pub(super) functions: u32,
    pub(super) upvalues: u32,
    pub(super) names: u32,
    pub(super) name_bytes: u32,
    pub(super) literals: u32,
    pub(super) literal_bytes: u32,
    pub(super) code_words: u32,
    pub(super) data_words: u32,
    pub(super) span_bytes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Header {
    /// Whether the parser accepted proposal syntax.
    pub(super) proposals: bool,
    pub(super) build: [u8; 32],
    pub(super) source: SourceHash,
    pub(super) counts: Counts,
}

fn digest_words(digest: &[u8; 32]) -> impl Iterator<Item = u32> + '_ {
    digest
        .chunks_exact(4)
        .map(|part| u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
}

fn digest_of(words: &[u32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (part, word) in out.chunks_exact_mut(4).zip(words) {
        part.copy_from_slice(&word.to_le_bytes());
    }
    out
}

impl Header {
    pub(super) fn to_words(self) -> Vec<u32> {
        let counts = self.counts;
        let mut words = vec![MAGIC, u32::from(self.proposals)];
        words.extend(digest_words(&self.build));
        words.extend(digest_words(&self.source));
        words.extend([
            counts.source_len,
            counts.functions,
            counts.upvalues,
            counts.names,
            counts.name_bytes,
            counts.literals,
            counts.literal_bytes,
            counts.code_words,
            counts.data_words,
            counts.span_bytes,
        ]);
        debug_assert_eq!(words.len(), HEADER_WORDS);
        words
    }

    /// Reads the header of a stored script, or returns `None` for something else.
    pub(super) fn from_words(words: &[u32]) -> Option<Self> {
        if words.len() != HEADER_WORDS || words[0] != MAGIC {
            return None;
        }
        let counts = &words[18..];
        Some(Self {
            proposals: words[1] != 0,
            build: digest_of(&words[2..10]),
            source: digest_of(&words[10..18]),
            counts: Counts {
                source_len: counts[0],
                functions: counts[1],
                upvalues: counts[2],
                names: counts[3],
                name_bytes: counts[4],
                literals: counts[5],
                literal_bytes: counts[6],
                code_words: counts[7],
                data_words: counts[8],
                span_bytes: counts[9],
            },
        })
    }
}

/// Where each section starts, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Layout {
    pub(super) records: usize,
    pub(super) upvalues: usize,
    pub(super) names: usize,
    pub(super) literals: usize,
    pub(super) code: usize,
    pub(super) data: usize,
    pub(super) name_bytes: usize,
    pub(super) literal_bytes: usize,
    /// Last, because only errors read them.
    pub(super) spans: usize,
    pub(super) end: usize,
}

impl Layout {
    pub(super) fn new(counts: &Counts) -> Self {
        let mut at = HEADER_WORDS * 4;
        let mut section = |count: u32, size: usize| {
            let start = at;
            at += count as usize * size;
            start
        };
        Self {
            records: section(counts.functions, RECORD_WORDS * 4),
            upvalues: section(counts.upvalues, 4),
            // One more than names, so that each name ends where the next one starts.
            names: section(counts.names + 1, 4),
            literals: section(counts.literals, LITERAL_WORDS * 4),
            code: section(counts.code_words, 4),
            data: section(counts.data_words, 4),
            name_bytes: section(counts.name_bytes, 1),
            literal_bytes: section(counts.literal_bytes, 1),
            spans: section(counts.span_bytes, 1),
            end: at,
        }
    }
}

/// Short code that is loaded together with the function around it. A stub would cost as much.
pub(super) const RECORD_EAGER: u16 = 1 << 0;
/// Running this function depends on its spans, so they are loaded with it.
pub(super) const RECORD_SPANS: u16 = 1 << 1;

pub(super) const RECORD_WORDS: usize = 22;
/// `[start, kind | units << 2]` of a string or bigint in the literal bytes.
pub(super) const LITERAL_WORDS: usize = 2;
pub(super) const LITERAL_LATIN1: u32 = 0;
pub(super) const LITERAL_UTF16: u32 = 1;
pub(super) const LITERAL_BIGINT: u32 = 2;
/// `[start, end, handler, register | finally << 8]` of an exception handler.
pub(super) const HANDLER_WORDS: usize = 4;

/// A chunk refers to a name by its place in the name table of the script. This is no name.
pub(super) const NO_NAME: u32 = u32::MAX;
/// The atom is the hidden symbol made from the name, see `private_atom`.
pub(super) const NAME_PRIVATE: u32 = 1 << 31;
/// The inline cache belongs to an object literal, see `literal_ic_slot`.
pub(super) const NAME_LITERAL: u32 = 1 << 30;
pub(super) const NAME_INDEX: u32 = NAME_LITERAL - 1;

/// Set in a string or bigint constant whose payload is a place in the literal table. Without it
/// the payload is one of the static strings.
pub(super) const CONST_LITERAL: u64 = 1 << 32;

/// What a stub needs to know about its function, and where the rest is. Functions are numbered
/// breadth first, so the children of a function are next to each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) name: u32,
    pub(super) flags: u16,
    pub(super) param_count: u16,
    pub(super) length: u16,
    pub(super) max_regs: u16,
    /// `RECORD_*` bits.
    pub(super) bits: u16,
    pub(super) expected_slots: u8,
    pub(super) ctor_samples: u8,
    pub(super) code_at: u32,
    /// Zero for a function that was left out of the file.
    pub(super) code_len: u32,
    pub(super) data_at: u32,
    pub(super) consts: u32,
    pub(super) atoms: u32,
    pub(super) ics: u32,
    pub(super) handlers: u32,
    pub(super) upvalues_at: u32,
    pub(super) upvalues: u32,
    pub(super) first_child: u32,
    pub(super) children: u32,
    pub(super) source_span: Span,
    pub(super) text_span: Span,
    pub(super) body_start: u32,
    pub(super) spans_at: u32,
    pub(super) span_bytes: u32,
}

const fn pair(low: u16, high: u16) -> u32 {
    low as u32 | (high as u32) << 16
}

impl Record {
    pub(super) const fn has(&self, bit: u16) -> bool {
        self.bits & bit != 0
    }

    pub(super) const fn to_words(self) -> [u32; RECORD_WORDS] {
        let samples = u16::from_le_bytes([self.expected_slots, self.ctor_samples]);
        [
            self.name,
            pair(self.flags, self.param_count),
            pair(self.length, self.max_regs),
            pair(self.bits, samples),
            self.code_at,
            self.code_len,
            self.data_at,
            self.consts,
            self.atoms,
            self.ics,
            self.handlers,
            self.upvalues_at,
            self.upvalues,
            self.first_child,
            self.children,
            self.source_span.start,
            self.source_span.end,
            self.text_span.start,
            self.text_span.end,
            self.body_start,
            self.spans_at,
            self.span_bytes,
        ]
    }

    pub(super) const fn from_words(words: &[u32; RECORD_WORDS]) -> Self {
        let samples = (words[3] >> 16) as u16;
        Self {
            name: words[0],
            flags: words[1] as u16,
            param_count: (words[1] >> 16) as u16,
            length: words[2] as u16,
            max_regs: (words[2] >> 16) as u16,
            bits: words[3] as u16,
            expected_slots: samples as u8,
            ctor_samples: (samples >> 8) as u8,
            code_at: words[4],
            code_len: words[5],
            data_at: words[6],
            consts: words[7],
            atoms: words[8],
            ics: words[9],
            handlers: words[10],
            upvalues_at: words[11],
            upvalues: words[12],
            first_child: words[13],
            children: words[14],
            source_span: Span::new(words[15], words[16]),
            text_span: Span::new(words[17], words[18]),
            body_start: words[19],
            spans_at: words[20],
            span_bytes: words[21],
        }
    }
}

/// Fits in the two low bits of the first number of a run. The real count follows then.
const MANY_WORDS: u64 = 3;

/// Appends the spans of a function. Neighbors with the same span are one run: its number of
/// words, the distance from the start of the run before, and its length. The first distance is
/// from `origin`. Two or three bytes hold most runs.
pub(super) fn pack_spans(spans: &[Span], origin: u32, out: &mut Vec<u8>) {
    let mut last = origin;
    for run in spans.chunk_by(|left, right| left == right) {
        let Span { start, end } = run[0];
        let distance = start.wrapping_sub(last) as i32;
        let zigzag = ((distance << 1) ^ (distance >> 31)) as u32;
        let count = run.len() as u64;
        let short = (count - 1).min(MANY_WORDS);
        write_number(out, u64::from(zigzag) << 2 | short);
        if short == MANY_WORDS {
            write_number(out, count);
        }
        write_number(out, u64::from(end.wrapping_sub(start)));
        last = start;
    }
}

fn write_number(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// The runs that `pack_spans` wrote, each with its number of words.
pub(super) fn span_runs(packed: &[u8], origin: u32) -> impl Iterator<Item = (usize, Span)> + '_ {
    let mut bytes = packed.iter();
    let mut start = origin;
    core::iter::from_fn(move || {
        let head = read_number(&mut bytes)?;
        let count = match head & MANY_WORDS {
            MANY_WORDS => read_number(&mut bytes)?,
            fewer => fewer + 1,
        };
        let length = read_number(&mut bytes)? as u32;
        let zigzag = (head >> 2) as u32;
        start = start.wrapping_add((zigzag >> 1) ^ (zigzag & 1).wrapping_neg());
        Some((count as usize, Span::new(start, start.wrapping_add(length))))
    })
}

fn read_number(bytes: &mut core::slice::Iter<'_, u8>) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.next()?;
        value |= u64::from(byte & 0x7F) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}
