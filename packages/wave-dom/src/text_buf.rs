// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size chunked UTF-8 text arena for DOM text nodes.

use std::mem::size_of;
use std::ops::Range;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

mod bytes;
mod interner;

pub use bytes::{bytes_eq, bytes_eq_ignore_ascii_case};
pub use interner::{InternedStr, StringInterner};
pub(crate) use interner::hash_str;
#[cfg(test)]
use bytes::match_byte;
#[cfg(test)]
use interner::EMPTY;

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
        Self::slice(self.chunk(span.chunk), span)
    }

    /// Borrow the text covered by `span` in a buffer with no frozen chunks, which is the buffer of
    /// a `StringInterner`: nothing calls `sheet_source` or `compact_from` on it.
    #[inline]
    pub(crate) fn get_stored(&self, span: TextSpan) -> &str {
        if span.is_empty() {
            return "";
        }
        Self::slice(&self.chunks[span.chunk as usize], span)
    }

    #[inline(always)]
    fn slice(chunk: &str, span: TextSpan) -> &str {
        let start = span.offset as usize;
        &chunk[start..start + span.len as usize]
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

    /// Whether more than one node may hold `span`.
    pub(crate) fn is_shared(&self, span: TextSpan) -> bool {
        self.shared.contains(&span)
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

/// Slots a group probe reads at once, and the width of the control mirror tail.
const GROUP_WIDTH: usize = 16;

#[cfg(test)]
mod tests;
