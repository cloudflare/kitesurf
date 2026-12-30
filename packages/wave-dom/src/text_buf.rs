// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size chunked UTF-8 text arena for DOM text nodes.

use std::hash::{Hash, Hasher};
use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHasher, FxHashSet};

use crate::inline_style::DeferredText;

/// Target byte budget for each text chunk (fits in `u16` offset).
pub const TEXT_CHUNK_BYTES: usize = 64 * 1024;

/// Chunk slots before the reserved sentinel index `u16::MAX`; pushes past it degrade to empty.
const MAX_CHUNKS: usize = u16::MAX as usize;

/// Whether more than an eighth of a container's capacity is unused.
pub(crate) fn more_than_eighth_spare(capacity: usize, len: usize) -> bool {
    capacity.saturating_sub(len) > capacity / 8
}

const _: () = assert!(size_of::<TextSpan>() == 8);
const _: () = assert!(size_of::<InternedStr>() == 4);

/// Compact 8-byte location of a UTF-8 string inside a [`TextBuffer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextSpan {
    pub chunk: u16,
    pub offset: u16,
    pub len: u32,
}

impl TextSpan {
    /// Span returned for empty text; it never refers to a stored chunk.
    pub const EMPTY: Self = Self {
        chunk: 0,
        offset: 0,
        len: 0,
    };

    /// Whether this span contains no bytes.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Append-only chunked string storage shared by text nodes and interned strings.
#[derive(Debug, Default)]
pub struct TextBuffer {
    chunks: Vec<String>,
    // An empty chunk is a frozen stylesheet source. Appends copy out of it, leaving old
    // spans valid for rule comparison until the next compaction.
    frozen: FxHashMap<u16, Arc<str>>,
    // Order by length first so unique sizes need no scan of the sheet text.
    sheets: std::collections::BTreeSet<(usize, Arc<str>)>,
    // Spans copied into another node or shared by compaction, which in-place edits must not touch.
    shared: FxHashSet<TextSpan>,
}

impl TextBuffer {
    /// Create an empty buffer with no chunks allocated.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `text` and return its span.
    pub fn push(&mut self, text: &str) -> TextSpan {
        if text.is_empty() {
            return TextSpan::EMPTY;
        }
        if let Some(span) = self.append_to_current_chunk(text) {
            return span;
        }
        self.push_new_chunk(text)
    }

    /// Extend `span` with `extra`, reusing its chunk when it sits at the tail.
    pub fn append_in_place(&mut self, span: TextSpan, extra: &str) -> TextSpan {
        if extra.is_empty() {
            return span;
        }
        if span.is_empty() {
            return self.push(extra);
        }
        if let Some(extended) = self.extend_tail_in_place(span, extra) {
            return extended;
        }
        if let Some(extended) = self.grow_owned_chunk_in_place(span, extra) {
            return extended;
        }
        self.copy_join(span, extra)
    }

    /// Borrow the text covered by `span`, or `""` for an empty span.
    #[inline]
    pub fn get(&self, span: TextSpan) -> &str {
        if span.is_empty() {
            return "";
        }
        let chunk = self.chunk(span.chunk);
        let start = span.offset as usize;
        let end = start + span.len as usize;
        &chunk[start..end]
    }

    #[inline]
    fn chunk(&self, index: u16) -> &str {
        let chunk = &self.chunks[index as usize];
        if chunk.is_empty() {
            return self.frozen.get(&index).map_or("", |source| &**source);
        }
        chunk
    }

    /// Next free chunk index, reserving `u16::MAX` for the `DEFERRED` sentinel.
    fn next_chunk_index(&self) -> Option<u16> {
        (self.chunks.len() < MAX_CHUNKS).then(|| self.chunks.len() as u16)
    }

    /// The parser and DOM share a chunk. A compatibility rewrite may append rules after
    /// the DOM span, but must never change text visible through any existing span.
    pub(crate) fn sheet_source(
        &mut self,
        span: TextSpan,
        rewritten: Option<String>,
    ) -> (Arc<str>, Range<usize>) {
        let start = span.offset as usize;
        let range = start..start + span.len as usize;
        // Keep the active small-text chunk writable. Otherwise interleaved inserts and
        // style reads could consume a chunk index per node.
        if span.chunk as usize + 1 == self.chunks.len() && span.len < TEXT_CHUNK_BYTES as u32 / 2 {
            let css = rewritten.as_deref().unwrap_or_else(|| self.get(span));
            return (Arc::from(css), 0..css.len());
        }
        let chunk = self.chunk(span.chunk);
        let range = if let Some(css) = &rewritten {
            let len = css.len();
            if range != (0..chunk.len()) || !css.starts_with(chunk) {
                return (Arc::from(css.as_str()), 0..len);
            }
            0..len
        } else {
            if let Some(source) = self.frozen.get(&span.chunk) {
                return (source.clone(), range);
            }
            range
        };
        let text = rewritten.as_deref().unwrap_or(chunk);
        let key = (text.len(), Arc::<str>::from(text));
        let source = match self.sheets.get(&key) {
            Some((_, shared)) => shared.clone(),
            None => {
                let source = key.1.clone();
                self.sheets.insert(key);
                source
            }
        };
        self.chunks[span.chunk as usize] = String::new();
        self.frozen.insert(span.chunk, source.clone());
        (source, range)
    }

    pub(crate) fn compact_from(&mut self, old: &Self, span: TextSpan) -> TextSpan {
        // Repack small mixed chunks so a live node cannot pin unrelated dead text.
        let source = old
            .frozen
            .get(&span.chunk)
            .filter(|text| span.len as usize > TEXT_CHUNK_BYTES || span.len as usize == text.len());
        let (Some(source), Some(chunk)) = (source, self.next_chunk_index()) else {
            return self.push(old.get(span));
        };
        self.chunks.push(String::new());
        self.frozen.insert(chunk, source.clone());
        self.sheets.insert((source.len(), source.clone()));
        TextSpan { chunk, ..span }
    }

    /// Replace `_old` by appending `new_text` and returning its new span.
    pub fn replace(&mut self, _old: TextSpan, new_text: &str) -> TextSpan {
        self.push(new_text)
    }

    /// Note that another node reads `span` too, so in-place edits must not change it.
    pub(crate) fn mark_shared(&mut self, span: TextSpan) {
        self.shared.insert(span);
    }

    /// Overwrite the start of `span` when `text` fits, is unshared and ends on a char boundary.
    pub fn overwrite_in_place(&mut self, span: TextSpan, text: &str) -> Option<TextSpan> {
        if text.len() > span.len as usize || self.shared.contains(&span) {
            return None;
        }
        if span.is_empty() {
            return text.is_empty().then_some(span);
        }
        let len = u32::try_from(text.len()).ok()?;
        let chunk = self.chunks.get_mut(span.chunk as usize)?;
        let start = span.offset as usize;
        let end = start.checked_add(span.len as usize)?;
        let new_end = start.checked_add(text.len())?;
        if end > chunk.len() || !chunk.is_char_boundary(start) || !chunk.is_char_boundary(new_end) {
            return None;
        }
        let at_tail = end == chunk.len();
        chunk.replace_range(start..new_end, text);
        if at_tail {
            chunk.truncate(new_end);
        }
        Some(TextSpan {
            chunk: span.chunk,
            offset: span.offset,
            len,
        })
    }

    /// Number of allocated chunks.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Total number of stored text bytes across all chunks.
    pub fn total_bytes(&self) -> usize {
        self.chunks.iter().map(String::len).sum::<usize>() + self.frozen_bytes()
    }

    /// Bytes that all chunks reserve. A joined text gets a chunk of its own, so this can be far
    /// more than the stored bytes.
    pub fn reserved_bytes(&self) -> usize {
        self.chunks.iter().map(String::capacity).sum::<usize>() + self.frozen_bytes()
    }

    fn frozen_bytes(&self) -> usize {
        self.frozen.values().map(|chunk| chunk.len()).sum()
    }

    /// Bytes that a live text holds. One that outgrew the shared chunks has a chunk of its own, and
    /// the spare space there counts: without it, every append would copy the whole text.
    pub fn held_bytes(&self, span: TextSpan) -> usize {
        self.own_chunk(span)
            .map_or(span.len as usize, |index| self.chunks[index].capacity())
    }

    /// Give back the spare space of a text that has a chunk of its own. The next append to it has
    /// to grow the chunk again, so this is for texts that are complete for now.
    pub fn trim(&mut self, span: TextSpan) {
        if let Some(index) = self.own_chunk(span) {
            self.chunks[index].shrink_to_fit();
        }
    }

    fn own_chunk(&self, span: TextSpan) -> Option<usize> {
        let index = span.chunk as usize;
        let len = span.len as usize;
        let owns = len > TEXT_CHUNK_BYTES && self.chunks.get(index)?.len() == len;
        owns.then_some(index)
    }

    /// Give back spare chunk capacity after a parse when more than an eighth is unused.
    pub fn shrink_to_fit(&mut self) {
        if !more_than_eighth_spare(self.reserved_bytes(), self.total_bytes()) {
            return;
        }
        for chunk in &mut self.chunks {
            chunk.shrink_to_fit();
        }
        if more_than_eighth_spare(self.chunks.capacity(), self.chunks.len()) {
            self.chunks.shrink_to_fit();
        }
    }

    /// Drop all chunks and stored text.
    pub fn clear(&mut self) {
        self.chunks.clear();
        self.frozen.clear();
        self.sheets.clear();
        self.shared.clear();
    }

    fn append_to_current_chunk(&mut self, text: &str) -> Option<TextSpan> {
        let chunk_index = self.chunks.len().checked_sub(1)?;
        let chunk_u16 = u16::try_from(chunk_index).ok()?;
        let chunk = &mut self.chunks[chunk_index];
        if chunk.is_empty() {
            return None;
        }
        let offset = u16::try_from(chunk.len()).ok()?;
        let needed = chunk.len().checked_add(text.len())?;
        if chunk.capacity() < TEXT_CHUNK_BYTES {
            if needed > TEXT_CHUNK_BYTES {
                return None;
            }
            if needed > chunk.capacity() {
                let capacity = needed.next_power_of_two().min(TEXT_CHUNK_BYTES);
                chunk.reserve_exact(capacity - chunk.len());
            }
        } else if chunk.capacity() - chunk.len() < text.len() {
            return None;
        }
        let len = u32::try_from(text.len()).ok()?;
        chunk.push_str(text);
        Some(TextSpan {
            chunk: chunk_u16,
            offset,
            len,
        })
    }

    fn push_new_chunk(&mut self, text: &str) -> TextSpan {
        let Some(chunk) = self.next_chunk_index() else {
            return TextSpan::EMPTY;
        };
        let Ok(len) = u32::try_from(text.len()) else {
            return TextSpan::EMPTY;
        };
        let capacity = self.new_chunk_capacity(text.len());
        let mut buffer = String::with_capacity(capacity);
        buffer.push_str(text);
        self.chunks.push(buffer);
        TextSpan {
            chunk,
            offset: 0,
            len,
        }
    }

    /// Capacity for a new chunk; a chunk after a frozen placeholder starts small again.
    fn new_chunk_capacity(&self, text_len: usize) -> usize {
        if text_len >= TEXT_CHUNK_BYTES / 2 {
            return text_len;
        }
        let after_frozen = self.chunks.last().is_some_and(|chunk| chunk.is_empty());
        if self.chunks.is_empty() || after_frozen {
            return text_len.next_power_of_two().clamp(256, TEXT_CHUNK_BYTES);
        }
        TEXT_CHUNK_BYTES
    }

    fn extend_tail_in_place(&mut self, span: TextSpan, extra: &str) -> Option<TextSpan> {
        let chunk = self.chunks.get_mut(span.chunk as usize)?;
        let start = span.offset as usize;
        let end = start.checked_add(span.len as usize)?;
        if end != chunk.len() {
            return None;
        }
        let needed = chunk.len().checked_add(extra.len())?;
        if chunk.capacity() < TEXT_CHUNK_BYTES {
            if needed > TEXT_CHUNK_BYTES {
                return None;
            }
            if needed > chunk.capacity() {
                let capacity = needed.next_power_of_two().min(TEXT_CHUNK_BYTES);
                chunk.reserve_exact(capacity - chunk.len());
            }
        } else if chunk.capacity() - chunk.len() < extra.len() {
            return None;
        }
        let extra_len = u32::try_from(extra.len()).ok()?;
        let len = span.len.checked_add(extra_len)?;
        chunk.push_str(extra);
        let extended = TextSpan {
            chunk: span.chunk,
            offset: span.offset,
            len,
        };
        if self.shared.contains(&span) {
            self.shared.insert(extended);
        }
        Some(extended)
    }

    /// Grow a span that owns its entire chunk past the `u16` offset limit.
    fn grow_owned_chunk_in_place(&mut self, span: TextSpan, extra: &str) -> Option<TextSpan> {
        let chunk = self.chunks.get_mut(span.chunk as usize)?;
        if span.offset != 0 || span.len as usize != chunk.len() {
            return None;
        }
        let extra_len = u32::try_from(extra.len()).ok()?;
        let len = span.len.checked_add(extra_len)?;
        chunk.push_str(extra);
        let extended = TextSpan {
            chunk: span.chunk,
            offset: 0,
            len,
        };
        if self.shared.contains(&span) {
            self.shared.insert(extended);
        }
        Some(extended)
    }

    fn copy_join(&mut self, span: TextSpan, extra: &str) -> TextSpan {
        let Some(total) = (span.len as usize).checked_add(extra.len()) else {
            return span;
        };
        let Some(chunk) = self.next_chunk_index() else {
            return span;
        };
        let Ok(len) = u32::try_from(total) else {
            return span;
        };
        let capacity = total
            .checked_next_power_of_two()
            .unwrap_or(total)
            .max(TEXT_CHUNK_BYTES);
        let mut buffer = String::with_capacity(capacity);
        buffer.push_str(self.get(span));
        buffer.push_str(extra);
        self.chunks.push(buffer);
        TextSpan {
            chunk,
            offset: 0,
            len,
        }
    }
}

/// Identifier of a string owned by a [`StringInterner`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InternedStr(NonZeroU32);

impl InternedStr {
    /// Identifier returned once the index space is exhausted; reads as the empty string.
    pub const EMPTY: Self = Self(match NonZeroU32::new(u32::MAX) {
        Some(raw) => raw,
        None => NonZeroU32::MIN,
    });

    fn new(index: u32) -> Self {
        let raw = index
            .checked_add(1)
            .expect("interned string index space is exhausted");
        Self(NonZeroU32::new(raw).expect("interned string id is non-zero"))
    }

    fn from_raw(raw: u32) -> Self {
        Self(NonZeroU32::new(raw).expect("bucket slot is non-zero"))
    }

    fn raw(self) -> u32 {
        self.0.get()
    }

    /// Return the zero-based slot index of this interned string.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }
}

/// Largest number of interned strings before pushes degrade to [`InternedStr::EMPTY`].
const MAX_INTERNED: usize = (u32::MAX - 1) as usize;

/// The span of a string in `StringInterner::deferred`. Chunk `u16::MAX` is reserved by
/// `MAX_CHUNKS`, so no real buffer span can collide with this sentinel.
const DEFERRED: TextSpan = TextSpan {
    chunk: u16::MAX,
    offset: u16::MAX,
    len: 0,
};

/// In a box of their own, as every document has this and few have any.
#[derive(Debug, Default)]
struct DeferredTexts {
    texts: FxHashMap<u32, DeferredText>,
}

/// The slots a new bucket table starts with; one 16-slot group.
const INITIAL_BUCKETS: usize = 16;

/// Slots a group probe reads at once, and the width of the control mirror tail.
const GROUP_WIDTH: usize = 16;

/// Control byte of a slot that holds no string.
const EMPTY: u8 = 0x80;

/// The seven hash bits a control byte keeps for every occupied slot.
#[inline]
fn h2(hash: u64) -> u8 {
    (hash >> 57) as u8
}

/// Bit mask of the bytes in `word` equal to `byte`, one bit per byte.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn swar_match_byte(word: u64, byte: u8) -> u8 {
    let x = word ^ (u64::from(byte) * 0x0101_0101_0101_0101);
    let high = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
    ((high >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) as u8
}

#[inline]
fn group_words(bytes: &[u8; 16]) -> (u64, u64) {
    let lo = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let hi = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    (lo, hi)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn match_words(words: (u64, u64), byte: u8) -> u16 {
    use core::arch::wasm32::{u64x2, u8x16_bitmask, u8x16_eq, u8x16_splat};
    u8x16_bitmask(u8x16_eq(u64x2(words.0, words.1), u8x16_splat(byte))) as u16
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn match_words(words: (u64, u64), byte: u8) -> u16 {
    u16::from(swar_match_byte(words.0, byte)) | (u16::from(swar_match_byte(words.1, byte)) << 8)
}

/// Bit mask of the slots in the group at `pos` whose control byte equals `byte`.
#[inline]
fn match_byte(ctrl: &[u8], pos: usize, byte: u8) -> u16 {
    let Ok(bytes) = <&[u8; 16]>::try_from(&ctrl[pos..pos + GROUP_WIDTH]) else {
        return 0;
    };
    match_words(group_words(bytes), byte)
}

/// Whether `a` and `b` hold the same bytes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    use core::arch::wasm32::{u64x2, u8x16_all_true, u8x16_eq};
    let mut i = 0;
    while i + 16 <= a.len() {
        let (Ok(aw), Ok(bw)) = (
            <&[u8; 16]>::try_from(&a[i..i + 16]),
            <&[u8; 16]>::try_from(&b[i..i + 16]),
        ) else {
            return false;
        };
        let (aw, bw) = (group_words(aw), group_words(bw));
        if !u8x16_all_true(u8x16_eq(u64x2(aw.0, aw.1), u64x2(bw.0, bw.1))) {
            return false;
        }
        i += 16;
    }
    bytes_eq_swar(&a[i..], &b[i..])
}

/// Whether `a` and `b` hold the same bytes.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bytes_eq_swar(a, b)
}

/// Compare the tail in 8-byte words, then single bytes.
#[inline(always)]
fn bytes_eq_swar(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i + 8 <= a.len() {
        if word_le(a, i) != word_le(b, i) {
            return false;
        }
        i += 8;
    }
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[inline(always)]
fn word_le(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ])
}

/// Whether `a` and `b` match under ASCII case folding.
#[inline(always)]
pub fn bytes_eq_ignore_ascii_case(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if bytes_eq(a, b) {
        return true;
    }
    a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// Per-document deduplicated string pool backed by a [`TextBuffer`].
#[derive(Debug, Default)]
pub struct StringInterner {
    buffer: TextBuffer,
    spans: Vec<TextSpan>,
    /// Strings that are only made when something reads them, by index. No two attributes share
    /// one.
    deferred: Box<DeferredTexts>,
    /// SwissTable control bytes: one per slot plus a 16-byte tail mirroring the first 16, so a
    /// group load never wraps or leaves the vector. `EMPTY` marks a free slot; an occupied one
    /// holds the top seven hash bits. A string is never removed before `clear`.
    ctrl: Vec<u8>,
    /// Raw id of the string in each slot; zero where `ctrl` is `EMPTY`.
    slots: Vec<u32>,
    used: usize,
}

/// Threshold above which attribute values bypass hash-table deduplication.
const MAX_INTERN_BYTES: usize = 32;

const _: () = assert!(size_of::<Option<InternedStr>>() == 4);
const _: () = assert!(size_of::<u32>() == 4);

impl StringInterner {
    /// Create an empty interner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `value`, returning its stable identifier within this interner.
    pub fn intern(&mut self, value: &str) -> InternedStr {
        let hash = hash_str(value);
        if let Some(existing) = self.find_existing(hash, value) {
            return existing;
        }
        let interned = self.push_raw(value);
        if interned != InternedStr::EMPTY {
            self.insert_bucket(hash, interned);
        }
        interned
    }

    /// Intern short attribute tokens and store long unique values directly.
    pub fn intern_attr_value(&mut self, value: &str) -> InternedStr {
        if value.len() <= MAX_INTERN_BYTES {
            return self.intern(value);
        }
        self.push_unindexed(value)
    }

    /// Append `value` without hashing or adding it to the dedup index.
    pub fn push_unindexed(&mut self, value: &str) -> InternedStr {
        self.push_raw(value)
    }

    fn push_raw(&mut self, value: &str) -> InternedStr {
        if self.spans.len() >= MAX_INTERNED {
            return InternedStr::EMPTY;
        }
        let index = self.spans.len() as u32;
        let span = self.buffer.push(value);
        self.spans.push(span);
        InternedStr::new(index)
    }

    /// Store `text` in the place of `old` if that is a deferred text too, or as a new string.
    /// Repeated writes of one attribute therefore leave nothing behind.
    pub(crate) fn defer(&mut self, old: InternedStr, text: DeferredText) -> InternedStr {
        if let Some(slot) = self.deferred.texts.get_mut(&old.index()) {
            *slot = text;
            return old;
        }
        self.push_deferred(text)
    }

    fn push_deferred(&mut self, text: DeferredText) -> InternedStr {
        if self.spans.len() >= MAX_INTERNED {
            return InternedStr::EMPTY;
        }
        let index = self.spans.len() as u32;
        self.spans.push(DEFERRED);
        self.deferred.texts.insert(index, text);
        InternedStr::new(index)
    }

    /// Drop the text `id` if it is deferred, when its attribute is gone or got another value. Its
    /// declarations would stay until the next compaction.
    pub(crate) fn forget_deferred(&mut self, id: InternedStr) {
        self.deferred.texts.remove(&id.index());
    }

    /// Take over the attribute value `id` of `other`. A text that nothing has read yet is not made
    /// for this either.
    pub(crate) fn adopt_attr_value(&mut self, other: &Self, id: InternedStr) -> InternedStr {
        match other.deferred.texts.get(&id.index()) {
            Some(text) => self.push_deferred(text.clone()),
            None => self.intern_attr_value(other.get(id)),
        }
    }

    /// Clone an attribute value within this interner; deferred style slots cannot be aliased.
    pub(crate) fn clone_attr_value(&mut self, id: InternedStr) -> InternedStr {
        if let Some(text) = self.deferred.texts.get(&id.index()).cloned() {
            return self.push_deferred(text);
        }
        id
    }

    /// Bytes that `id` takes in the buffer. A deferred text takes none, even after something read
    /// it.
    pub(crate) fn stored_bytes(&self, id: InternedStr) -> usize {
        if id == InternedStr::EMPTY {
            return 0;
        }
        self.spans[id.index() as usize].len as usize
    }

    #[cfg(test)]
    pub(crate) fn deferred_count(&self) -> usize {
        self.deferred.texts.len()
    }

    /// Return the text for `id`.
    #[inline]
    pub fn get(&self, id: InternedStr) -> &str {
        if id == InternedStr::EMPTY {
            return "";
        }
        let span = self.spans[id.index() as usize];
        if span == DEFERRED {
            return self
                .deferred
                .texts
                .get(&id.index())
                .map_or("", DeferredText::text);
        }
        self.buffer.get(span)
    }

    /// Number of unique strings currently interned.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Total bytes stored in the backing text buffer.
    pub fn total_bytes(&self) -> usize {
        self.buffer.total_bytes()
    }

    /// Bytes reserved for the strings and their spans, including strings that nothing refers to
    /// any more.
    pub fn reserved_bytes(&self) -> usize {
        self.buffer.reserved_bytes()
            + size_of_val(self.spans.as_slice())
            + size_of_val(self.ctrl.as_slice())
            + size_of_val(self.slots.as_slice())
    }

    /// Whether no strings are currently interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Give back spare capacity after a parse when more than an eighth is unused.
    pub fn shrink_to_fit(&mut self) {
        self.buffer.shrink_to_fit();
        if more_than_eighth_spare(self.spans.capacity(), self.spans.len()) {
            self.spans.shrink_to_fit();
        }
        let needed = (self.used * 8 / 7 + 1)
            .next_power_of_two()
            .max(INITIAL_BUCKETS);
        if self.slots.len() > needed {
            self.rehash(needed);
        }
        if more_than_eighth_spare(self.deferred.texts.capacity(), self.deferred.texts.len()) {
            self.deferred.texts.shrink_to_fit();
        }
    }

    /// Drop all interned strings and reset the arena.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.spans.clear();
        self.deferred.texts.clear();
        self.ctrl.clear();
        self.slots.clear();
        self.used = 0;
    }

    fn find_existing(&self, hash: u64, value: &str) -> Option<InternedStr> {
        let capacity = self.slots.len();
        if capacity == 0 {
            return None;
        }
        let mask = capacity - 1;
        let tag = h2(hash);
        let mut pos = (hash as usize) & mask;
        for _ in 0..capacity / GROUP_WIDTH {
            let candidates = match_byte(&self.ctrl, pos, tag);
            if let Some(found) = self.match_slots(pos, mask, candidates, value) {
                return Some(found);
            }
            if match_byte(&self.ctrl, pos, EMPTY) != 0 {
                return None;
            }
            pos = (pos + GROUP_WIDTH) & mask;
        }
        None
    }

    /// The candidate slot of the group at `pos` whose text equals `value`.
    fn match_slots(
        &self,
        pos: usize,
        mask: usize,
        mut candidates: u16,
        value: &str,
    ) -> Option<InternedStr> {
        while candidates != 0 {
            let bit = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            let slot = (pos + bit) & mask;
            let interned = InternedStr::from_raw(self.slots[slot]);
            if bytes_eq(self.text_of(interned).as_bytes(), value.as_bytes()) {
                return Some(interned);
            }
        }
        None
    }

    /// The text an indexed string holds. A deferred one has no text in the buffer.
    fn text_of(&self, interned: InternedStr) -> &str {
        self.buffer.get(self.spans[interned.index() as usize])
    }

    fn insert_bucket(&mut self, hash: u64, interned: InternedStr) {
        let capacity = self.slots.len();
        if capacity == 0 || self.used * 8 >= capacity * 7 {
            let grown = if capacity == 0 {
                INITIAL_BUCKETS
            } else {
                capacity * 2
            };
            self.rehash(grown);
        }
        self.place(hash, interned);
    }

    /// Write the control byte of `slot`, keeping the mirror tail in step.
    #[inline]
    fn write_ctrl(&mut self, slot: usize, tag: u8) {
        self.ctrl[slot] = tag;
        if slot < GROUP_WIDTH {
            let mirror = self.slots.len() + slot;
            self.ctrl[mirror] = tag;
        }
    }

    /// Put `interned` in the first free slot of the probe sequence of `hash`.
    fn place(&mut self, hash: u64, interned: InternedStr) {
        let capacity = self.slots.len();
        let mask = capacity - 1;
        let tag = h2(hash);
        let mut pos = (hash as usize) & mask;
        loop {
            let empties = match_byte(&self.ctrl, pos, EMPTY);
            if empties != 0 {
                let bit = empties.trailing_zeros() as usize;
                let slot = (pos + bit) & mask;
                self.write_ctrl(slot, tag);
                self.slots[slot] = interned.raw();
                self.used += 1;
                return;
            }
            pos = (pos + GROUP_WIDTH) & mask;
        }
    }

    /// Place every indexed string again in a table of `capacity` slots, by the hash of its text.
    /// The control bytes keep only seven hash bits, so this hashes each text again; that is one
    /// hash per string per doubling, the same cost as before.
    fn rehash(&mut self, capacity: usize) {
        let old_ctrl = std::mem::replace(&mut self.ctrl, vec![EMPTY; capacity + GROUP_WIDTH]);
        let old_slots = std::mem::replace(&mut self.slots, vec![0; capacity]);
        self.used = 0;
        for (&tag, &raw) in old_ctrl.iter().zip(&old_slots) {
            if tag == EMPTY {
                continue;
            }
            let interned = InternedStr::from_raw(raw);
            let hash = hash_str(self.text_of(interned));
            self.place(hash, interned);
        }
    }
}

pub(crate) fn hash_str(value: &str) -> u64 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{
        bytes_eq, bytes_eq_ignore_ascii_case, hash_str, match_byte, StringInterner, TextBuffer,
        TextSpan, EMPTY, GROUP_WIDTH, MAX_CHUNKS, TEXT_CHUNK_BYTES,
    };

    #[test]
    fn bytes_eq_checks_every_length_and_tail() {
        for len in [0usize, 7, 8, 15, 16, 17, 31, 32] {
            let a: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
            let mut b = a.clone();
            assert!(bytes_eq(&a, &b), "equal len {len}");
            if len > 0 {
                b[len - 1] ^= 1;
                assert!(!bytes_eq(&a, &b), "last byte len {len}");
                assert!(!bytes_eq(&a, &a[..len - 1]));
            }
        }
        assert!(bytes_eq("\u{00e9}abc".as_bytes(), "\u{00e9}abc".as_bytes()));
        assert!(bytes_eq_ignore_ascii_case(b"AbCd", b"aBcD"));
        assert!(!bytes_eq_ignore_ascii_case(b"AbCd", b"aBcE"));
    }

    #[test]
    fn empty_spans_do_not_allocate() {
        let mut buffer = TextBuffer::new();
        let span = buffer.push("");
        assert_eq!(span, TextSpan::EMPTY);
        assert_eq!(buffer.chunk_count(), 0);
        assert_eq!(buffer.total_bytes(), 0);
        assert_eq!(buffer.get(span), "");
        assert_eq!(buffer.append_in_place(TextSpan::EMPTY, ""), TextSpan::EMPTY);
        let appended = buffer.append_in_place(TextSpan::EMPTY, "abc");
        assert_eq!(buffer.get(appended), "abc");
        assert_eq!(buffer.chunk_count(), 1);
    }

    #[test]
    fn allocates_and_reads_across_multiple_chunks() {
        let mut buffer = TextBuffer::new();
        let first_text = "a".repeat(TEXT_CHUNK_BYTES / 2);
        let second_text = "b".repeat(TEXT_CHUNK_BYTES);
        let first = buffer.push(&first_text);
        let second = buffer.push(&second_text);
        assert_eq!(first.chunk, 0);
        assert_eq!(first.offset, 0);
        assert_eq!(second.chunk, 1);
        assert_eq!(second.offset, 0);
        assert_eq!(buffer.chunk_count(), 2);
        assert_eq!(buffer.get(first), first_text);
        assert_eq!(buffer.get(second), second_text);
        assert_eq!(buffer.total_bytes(), first_text.len() + second_text.len());
        let third = buffer.push("tail");
        assert_eq!(third.chunk, 2);
        assert_eq!(buffer.chunk_count(), 3);
        assert_eq!(buffer.get(third), "tail");
        buffer.clear();
        assert_eq!(buffer.chunk_count(), 0);
        assert_eq!(buffer.total_bytes(), 0);
        assert_eq!(buffer.get(TextSpan::EMPTY), "");
        let reused = buffer.push("again");
        assert_eq!(reused.chunk, 0);
        assert_eq!(buffer.get(reused), "again");
    }

    #[test]
    fn small_first_chunk_grows_progressively() {
        let mut buffer = TextBuffer::new();
        let texts: Vec<String> = (0..5).map(|i| format!("{i:020}")).collect();
        let spans: Vec<TextSpan> = texts.iter().map(|text| buffer.push(text)).collect();
        assert_eq!(buffer.chunk_count(), 1);
        assert!(buffer.chunks[0].capacity() <= 1024);
        assert_eq!(buffer.total_bytes(), 100);
        for (span, text) in spans.iter().zip(&texts) {
            assert_eq!(buffer.get(*span), text);
        }
    }

    #[test]
    fn first_chunk_grows_to_full_before_opening_next_chunk() {
        let mut buffer = TextBuffer::new();
        let first_text = "a".repeat(1024);
        let second_text = "b".repeat(TEXT_CHUNK_BYTES - 1024);
        let first = buffer.push(&first_text);
        assert_eq!(buffer.chunks[0].capacity(), 1024);
        let second = buffer.push(&second_text);
        assert_eq!(second.chunk, 0);
        assert_eq!(second.offset, 1024);
        assert_eq!(buffer.chunks[0].capacity(), TEXT_CHUNK_BYTES);
        let third = buffer.push("c");
        assert_eq!(third.chunk, 1);
        assert_eq!(buffer.chunks[1].capacity(), TEXT_CHUNK_BYTES);
        assert_eq!(buffer.get(first), first_text);
        assert_eq!(buffer.get(second), second_text);
        assert_eq!(buffer.get(third), "c");
    }

    #[test]
    fn oversized_text_gets_a_dedicated_exact_chunk() {
        let mut buffer = TextBuffer::new();
        let big = "😀".repeat(TEXT_CHUNK_BYTES / 4 + 8);
        assert!(big.len() > TEXT_CHUNK_BYTES);
        let span = buffer.push(&big);
        assert_eq!(span.chunk, 0);
        assert_eq!(span.offset, 0);
        assert_eq!(span.len as usize, big.len());
        assert_eq!(buffer.chunks[0].capacity(), big.len());
        assert_eq!(buffer.get(span), big);
        let small = buffer.push("x");
        assert_eq!(small.chunk, 1);
        assert_eq!(buffer.chunk_count(), 2);
        assert_eq!(buffer.get(small), "x");
    }

    #[test]
    fn append_in_place_extends_tail_in_same_chunk() {
        let mut buffer = TextBuffer::new();
        let span = buffer.push("hello");
        let extended = buffer.append_in_place(span, " world");
        assert_eq!(extended.chunk, span.chunk);
        assert_eq!(extended.offset, span.offset);
        assert_eq!(extended.len, 11);
        assert_eq!(buffer.chunk_count(), 1);
        assert_eq!(buffer.total_bytes(), 11);
        assert_eq!(buffer.get(extended), "hello world");
        assert_eq!(buffer.get(span), "hello");
        assert_eq!(buffer.append_in_place(extended, ""), extended);
        let next = buffer.push("!");
        assert_eq!(next.chunk, 0);
        assert_eq!(next.offset, 11);
        assert_eq!(buffer.get(next), "!");
    }

    #[test]
    fn append_in_place_copies_when_span_is_not_chunk_tail() {
        let mut buffer = TextBuffer::new();
        let first = buffer.push("a");
        let second = buffer.push("b");
        assert_eq!(second.offset, 1);
        let joined = buffer.append_in_place(first, "c");
        assert_ne!(joined.chunk, first.chunk);
        assert_eq!(joined.offset, 0);
        assert_eq!(joined.len, 2);
        assert_eq!(buffer.get(joined), "ac");
        assert_eq!(buffer.get(second), "b");
        assert_eq!(buffer.chunk_count(), 2);
    }

    #[test]
    fn append_in_place_grows_owned_chunk_when_tail_lacks_capacity() {
        let mut buffer = TextBuffer::new();
        let full_text = "a".repeat(TEXT_CHUNK_BYTES);
        let full = buffer.push(&full_text);
        assert_eq!(buffer.chunks[full.chunk as usize].len(), TEXT_CHUNK_BYTES);
        let extended = buffer.append_in_place(full, "b");
        assert_eq!(extended.chunk, full.chunk);
        assert_eq!(extended.offset, 0);
        assert_eq!(extended.len as usize, full_text.len() + 1);
        assert_eq!(buffer.chunk_count(), 1);
        let value = buffer.get(extended);
        assert_eq!(value.len(), full_text.len() + 1);
        assert!(value.ends_with('b'));
        assert_eq!(buffer.get(full), full_text);

        let mut partial = TextBuffer::new();
        let near_full = "x".repeat(TEXT_CHUNK_BYTES - 1);
        let near = partial.push(&near_full);
        let extended = partial.append_in_place(near, "yz");
        assert_eq!(extended.chunk, near.chunk);
        assert_eq!(partial.chunk_count(), 1);
        assert_eq!(partial.get(extended), format!("{near_full}yz"));
    }

    #[test]
    fn large_text_appends_stay_linear() {
        let piece = "z".repeat(512);
        let expected = piece.repeat(1000);

        let mut fresh = TextBuffer::new();
        let mut span = fresh.push(&piece);
        for _ in 1..1000 {
            span = fresh.append_in_place(span, &piece);
        }
        assert_eq!(fresh.get(span), expected);
        assert!(fresh.chunk_count() <= 4);
        let capacity: usize = fresh.chunks.iter().map(String::capacity).sum();
        assert!(capacity < 2 * 1024 * 1024);

        let mut shared = TextBuffer::new();
        let prefix = shared.push("prefix");
        let mut span = shared.push(&piece);
        for _ in 1..1000 {
            span = shared.append_in_place(span, &piece);
        }
        assert_eq!(shared.get(span), expected);
        assert_eq!(shared.get(prefix), "prefix");
        assert!(shared.chunk_count() <= 4);
        let capacity: usize = shared.chunks.iter().map(String::capacity).sum();
        assert!(capacity < 2 * 1024 * 1024);
    }

    #[test]
    fn replace_appends_a_new_span() {
        let mut buffer = TextBuffer::new();
        let old = buffer.push("old");
        let new = buffer.replace(old, "new");
        assert_eq!(buffer.get(old), "old");
        assert_eq!(buffer.get(new), "new");
        assert_eq!(buffer.chunk_count(), 1);
        assert_eq!(buffer.total_bytes(), 6);
    }

    #[test]
    fn interleaved_frozen_stylesheet_starts_a_small_chunk() {
        let mut buffer = TextBuffer::new();
        let big = "a".repeat(TEXT_CHUNK_BYTES / 2);
        let span = buffer.push(&big);
        let (source, range) = buffer.sheet_source(span, None);
        assert_eq!(&source[range], big);
        let small = buffer.push("x");
        assert_eq!(small.chunk, 1);
        assert_eq!(buffer.get(small), "x");
        assert_eq!(buffer.get(span), big);
        assert!(
            buffer.chunks[1].capacity() <= 256,
            "capacity {}",
            buffer.chunks[1].capacity()
        );
    }

    #[test]
    fn chunk_index_exhaustion_degrades_without_panic() {
        let mut buffer = TextBuffer::new();
        buffer.chunks = vec![String::new(); MAX_CHUNKS];
        let span = buffer.push("overflow");
        assert_eq!(span, TextSpan::EMPTY);
        assert_eq!(buffer.get(span), "");
        assert_eq!(buffer.chunk_count(), MAX_CHUNKS);
        assert_eq!(MAX_CHUNKS, u16::MAX as usize);
        let old = TextSpan {
            chunk: 0,
            offset: 0,
            len: 1,
        };
        assert_eq!(buffer.append_in_place(old, "more"), old);
    }

    #[test]
    fn utf8_multibyte_and_emoji_round_trip() {
        let mut buffer = TextBuffer::new();
        let text = "héllo 🌍 日本語";
        let span = buffer.push(text);
        assert_eq!(span.len as usize, text.len());
        assert_eq!(buffer.get(span), text);
        let extended = buffer.append_in_place(span, " — 🚀");
        assert_eq!(extended.chunk, span.chunk);
        assert_eq!(extended.len as usize, text.len() + " — 🚀".len());
        assert_eq!(buffer.get(extended), "héllo 🌍 日本語 — 🚀");
        let first = buffer.push("é");
        let second = buffer.push("漢");
        let joined = buffer.append_in_place(first, "🚀");
        assert_ne!(joined.chunk, first.chunk);
        assert_eq!(buffer.get(joined), "é🚀");
        assert_eq!(buffer.get(second), "漢");
    }

    fn assert_mirror(interner: &StringInterner) {
        let capacity = interner.slots.len();
        assert_eq!(
            interner.ctrl[capacity..capacity + GROUP_WIDTH],
            interner.ctrl[..GROUP_WIDTH]
        );
    }

    #[test]
    fn interner_grows_past_two_thousand_strings() {
        let mut interner = StringInterner::new();
        let texts: Vec<String> = (0..2500).map(|i| format!("tag-{i}")).collect();
        let ids: Vec<_> = texts.iter().map(|text| interner.intern(text)).collect();
        assert_eq!(interner.len(), texts.len());
        for (text, id) in texts.iter().zip(&ids) {
            assert_eq!(interner.intern(text), *id);
            assert_eq!(interner.get(*id), text);
        }
        assert_mirror(&interner);
    }

    #[test]
    fn interner_empty_string_clear_and_reuse() {
        let mut interner = StringInterner::new();
        assert_eq!(interner.intern(""), interner.intern(""));
        let empty = interner.intern("");
        assert_eq!(interner.get(empty), "");
        for i in 0..200 {
            interner.intern(&format!("class-{i}"));
        }
        interner.clear();
        assert!(interner.is_empty() && interner.ctrl.is_empty() && interner.slots.is_empty());
        let id = interner.intern("div");
        assert_eq!(id.index(), 0);
        assert_eq!(interner.get(id), "div");
        assert_mirror(&interner);
    }

    #[test]
    fn interner_probes_across_mirror_boundary() {
        let mut interner = StringInterner::new();
        for i in 0..15 {
            interner.intern(&format!("seed-{i}"));
        }
        let capacity = interner.slots.len();
        assert_eq!(capacity, 32);
        let mask = capacity - 1;
        let texts: Vec<String> = (0..512)
            .map(|i| format!("wrap-{i}"))
            .filter(|text| (hash_str(text) as usize) & mask >= capacity - GROUP_WIDTH)
            .take(6)
            .collect();
        assert!(!texts.is_empty());
        for text in &texts {
            let id = interner.intern(text);
            assert_eq!(interner.intern(text), id);
            assert_eq!(interner.get(id), text);
        }
        assert_mirror(&interner);
    }

    #[test]
    fn match_byte_reads_mirror_tail_at_group_end() {
        let capacity = GROUP_WIDTH;
        let mut ctrl = vec![EMPTY; capacity + GROUP_WIDTH];
        for slot in [2usize, 14] {
            ctrl[slot] = 0x05;
            ctrl[capacity + slot] = 0x05;
        }
        assert_eq!(match_byte(&ctrl, 12, 0x05), (1 << 2) | (1 << 6));
        assert_eq!(match_byte(&ctrl, 0, 0x05), (1 << 2) | (1 << 14));
        assert_eq!(match_byte(&ctrl, 12, EMPTY), 0xFFBB);
    }

    #[test]
    fn overwrite_in_place_reuses_a_fitting_prefix() {
        let mut buffer = TextBuffer::new();
        let first = buffer.push("hello world");
        let second = buffer.push("tail");
        let replaced = buffer.overwrite_in_place(first, "hi").expect("fits");
        assert_eq!(replaced.chunk, first.chunk);
        assert_eq!(replaced.offset, first.offset);
        assert_eq!(buffer.get(replaced), "hi");
        assert_eq!(buffer.get(second), "tail");
        assert!(buffer.overwrite_in_place(replaced, "too long").is_none());
        let tail = buffer.push("end");
        let shortened = buffer.overwrite_in_place(tail, "x").expect("fits");
        assert_eq!(buffer.get(shortened), "x");
        assert_eq!(buffer.total_bytes(), 16);
        let extended = buffer.append_in_place(shortened, "yz");
        assert_eq!(buffer.get(extended), "xyz");
        assert_eq!(buffer.get(second), "tail");
        assert_eq!(buffer.total_bytes(), 18);
    }

    #[test]
    fn overwrite_in_place_handles_equal_multibyte_and_shared_text() {
        let mut buffer = TextBuffer::new();
        let span = buffer.push("héllo wörld");
        let same = buffer
            .overwrite_in_place(span, "héllo wörld")
            .expect("equal");
        assert_eq!(same, span);
        assert_eq!(buffer.get(same), "héllo wörld");
        let shorter = buffer.overwrite_in_place(span, "héllo").expect("multibyte");
        assert_eq!(buffer.get(shorter), "héllo");
        let shared = buffer.push("shared text");
        buffer.mark_shared(shared);
        assert!(buffer.overwrite_in_place(shared, "short").is_none());
        assert_eq!(buffer.get(shared), "shared text");
        let grown = buffer.append_in_place(shared, "!");
        assert!(buffer.overwrite_in_place(grown, "x").is_none());
        assert_eq!(buffer.get(shared), "shared text");
        assert_eq!(buffer.get(grown), "shared text!");
    }
}
