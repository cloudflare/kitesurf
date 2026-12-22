// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout of a stored script. Everything is a little-endian 32-bit word except the text at
//! the end. The sections follow each other in the order of the header, which only counts.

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
