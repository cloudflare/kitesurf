// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout of a stored script or module. Everything is a little-endian 32-bit word except the
//! text at the end. The sections follow each other in the order of `Layout`, so the header only
//! counts.

use crate::error::Span;

/// A digest of a source text.
pub type SourceHash = [u8; 32];

/// The text of a script or a module. The embedder has the digest from its cache, so Wind does not
/// spend time on one for each page. A file is only used for the digest it was written with.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub text: &'a str,
    pub hash: SourceHash,
    /// Whether it is a module. The same text can be both, and then it has two files.
    pub module: bool,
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
pub(super) const HEADER_WORDS: usize = 29;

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
    /// Zero for a classic script.
    pub(super) module_words: u32,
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
            counts.module_words,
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
                module_words: counts[10],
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
    /// The tables of a module, see `Writer::module`.
    pub(super) module: usize,
    pub(super) code: usize,
    pub(super) data: usize,
    pub(super) name_bytes: usize,
    pub(super) literal_bytes: usize,
    /// The runs of all `SpanTable`s.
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
            module: section(counts.module_words, 4),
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

pub(super) const RECORD_WORDS: usize = 25;
/// `[start, kind | units << 2]` of a string or bigint in the literal bytes.
pub(super) const LITERAL_WORDS: usize = 2;
pub(super) const LITERAL_LATIN1: u32 = 0;
pub(super) const LITERAL_UTF16: u32 = 1;
pub(super) const LITERAL_BIGINT: u32 = 2;
/// `[start, end, handler, register | finally << 8]` of an exception handler.
pub(super) const HANDLER_WORDS: usize = 4;
/// `[word, byte, start]` of a `Checkpoint`.
pub(super) const CHECKPOINT_WORDS: usize = 3;

/// A chunk refers to a name by its place in the name table of the script. This is no name.
pub(super) const NO_NAME: u32 = u32::MAX;
/// The atom is the hidden symbol made from the name, see `private_atom`.
pub(super) const NAME_PRIVATE: u32 = 1 << 31;
/// The inline cache belongs to an object literal, see `literal_ic_slot`.
pub(super) const NAME_LITERAL: u32 = 1 << 30;
pub(super) const NAME_INDEX: u32 = NAME_LITERAL - 1;
/// The inline cache belongs to a private member. It has a place instead of a name, which is the
/// same in every page, see `InlineCache::private`. No literal has private names.
pub(super) const CACHE_PLACE: u32 = NAME_PRIVATE | NAME_LITERAL;

/// Set in a string or bigint constant whose payload is a place in the literal table. Without it
/// the payload is one of the static strings.
pub(super) const CONST_LITERAL: u64 = 1 << 32;

/// What a stub needs to know about its function, and where the rest is. Functions are numbered
/// breadth first, so the children of a function are next to each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) name: u32,
    pub(super) inferred_name: u32,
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
    pub(super) span_origin: u32,
    pub(super) checkpoints: u32,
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
            self.spans_at,
            self.span_bytes,
            self.span_origin,
            self.checkpoints,
            self.inferred_name,
            self.body_start,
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
            spans_at: words[19],
            span_bytes: words[20],
            span_origin: words[21],
            checkpoints: words[22],
            inferred_name: words[23],
            body_start: words[24],
        }
    }
}
