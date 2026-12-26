// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size chunked UTF-8 text arena for DOM text nodes.

use std::hash::{Hash, Hasher};
use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHasher};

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
        Some(TextSpan {
            chunk: span.chunk,
            offset: span.offset,
            len,
        })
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
        Some(TextSpan {
            chunk: span.chunk,
            offset: 0,
            len,
        })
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

/// The slots a new bucket table starts with.
const INITIAL_BUCKETS: usize = 8;

/// Bucket slots pack the top hash bits above the string id while ids fit in 20 bits.
const ID_BITS: u32 = 20;
const ID_MASK: u32 = (1 << ID_BITS) - 1;
const TAG_BITS: u32 = 32 - ID_BITS;

#[inline]
fn hash_tag(hash: u64) -> u32 {
    (hash >> (64 - TAG_BITS)) as u32
}

/// Per-document deduplicated string pool backed by a [`TextBuffer`].
#[derive(Debug, Default)]
pub struct StringInterner {
    buffer: TextBuffer,
    spans: Vec<TextSpan>,
    /// Strings that are only made when something reads them, by index. No two attributes share
    /// one.
    deferred: Box<DeferredTexts>,
    /// Open-addressed slots of interned strings by the hash of their text. A slot holds the id
    /// of the string, and while ids fit in 20 bits also the top 12 bits of its hash, which are
    /// compared before the text is read. A string is never removed before `clear`, which empties
    /// the slots too. `rehash` picks the form from the string count.
    buckets: Vec<u32>,
    tagged: bool,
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
        let index = self.push_raw(value);
        let interned = InternedStr::new(index);
        self.insert_bucket(hash, interned);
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
        InternedStr::new(self.push_raw(value))
    }

    fn push_raw(&mut self, value: &str) -> u32 {
        let index = u32::try_from(self.spans.len()).expect("interner index space is exhausted");
        let span = self.buffer.push(value);
        self.spans.push(span);
        index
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
        let index = u32::try_from(self.spans.len()).expect("interner index space is exhausted");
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

    /// Bytes that `id` takes in the buffer. A deferred text takes none, even after something read
    /// it.
    pub(crate) fn stored_bytes(&self, id: InternedStr) -> usize {
        self.spans[id.index() as usize].len as usize
    }

    #[cfg(test)]
    pub(crate) fn deferred_count(&self) -> usize {
        self.deferred.texts.len()
    }

    /// Return the text for `id`.
    #[inline]
    pub fn get(&self, id: InternedStr) -> &str {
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
            + size_of_val(self.buckets.as_slice())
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
        let needed = (self.used * 4 / 3 + 1)
            .next_power_of_two()
            .max(INITIAL_BUCKETS);
        if self.buckets.len() > needed {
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
        self.buckets.clear();
        self.tagged = false;
        self.used = 0;
    }

    fn find_existing(&self, hash: u64, value: &str) -> Option<InternedStr> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        let tag = hash_tag(hash);
        let tagged = self.tagged;
        for _ in 0..self.buckets.len() {
            let raw = self.buckets[slot];
            if raw == 0 {
                return None;
            }
            if tagged && raw >> ID_BITS != tag {
                slot = (slot + 1) & mask;
                continue;
            }
            let interned = InternedStr::from_raw(if tagged { raw & ID_MASK } else { raw });
            if self.text_of(interned) == value {
                return Some(interned);
            }
            slot = (slot + 1) & mask;
        }
        None
    }

    /// The text an indexed string holds. A deferred one has no text in the buffer.
    fn text_of(&self, interned: InternedStr) -> &str {
        self.buffer.get(self.spans[interned.index() as usize])
    }

    fn insert_bucket(&mut self, hash: u64, interned: InternedStr) {
        if self.buckets.is_empty() || (self.used + 1) * 4 > self.buckets.len() * 3 {
            let capacity = if self.buckets.is_empty() {
                INITIAL_BUCKETS
            } else {
                self.buckets.len() * 2
            };
            self.rehash(capacity);
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        while self.buckets[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        self.buckets[slot] = self.pack_slot(hash, interned);
        self.used += 1;
    }

    #[inline]
    fn pack_slot(&self, hash: u64, interned: InternedStr) -> u32 {
        if self.tagged {
            (hash_tag(hash) << ID_BITS) | interned.raw()
        } else {
            interned.raw()
        }
    }

    /// Place every indexed string again in a table of `capacity` slots, by the hash of its text.
    /// The old slots carry only 12 hash bits, so this hashes each text again; that is one hash
    /// per string per doubling, the same cost as before.
    fn rehash(&mut self, capacity: usize) {
        let old_tagged = self.tagged;
        self.tagged = self.spans.len() <= ID_MASK as usize;
        let old = std::mem::replace(&mut self.buckets, vec![0; capacity]);
        self.used = 0;
        let mask = capacity - 1;
        for raw in old {
            if raw == 0 {
                continue;
            }
            let id = if old_tagged { raw & ID_MASK } else { raw };
            let interned = InternedStr::from_raw(id);
            let hash = hash_str(self.text_of(interned));
            let mut slot = (hash as usize) & mask;
            while self.buckets[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.buckets[slot] = self.pack_slot(hash, interned);
            self.used += 1;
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
    use super::{TextBuffer, TextSpan, MAX_CHUNKS, TEXT_CHUNK_BYTES};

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
}
