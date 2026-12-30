// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Strings read in place. Comparing two strings or using one as a property key needs no copy,
//! and scripts do both far more often than they build new text.

use alloc::borrow::Cow;
use core::cmp::Ordering;
use core::ops::ControlFlow;
use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use smallvec::{SmallVec, smallvec};

use crate::error::JsError;
use crate::names;
use crate::value::StringId;

use super::ascii::SHORT;
use super::view::{STATIC_TEXT, alloc_shared_slot};
pub(super) use super::view::{alloc_buffer_slot, free_buffer, free_shared};
use super::{
    BUFFER_PARENT, JsStringData, NURSERY_PARENT, Pending, Piece, STATIC_LAST_ID, SourceText,
    StringArena, WIDE_PARENT, WideSlice,
};

#[derive(Clone, Copy)]
pub(crate) enum Text<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
    Wide(WideSlice<'a>),
}

impl<'a> Text<'a> {
    pub(crate) const EMPTY: Self = Self::Latin1(&[]);

    pub(crate) fn units(self) -> Cow<'a, [u16]> {
        match self {
            Self::Latin1(bytes) => bytes.iter().map(|&byte| u16::from(byte)).collect(),
            Self::Utf16(units) => Cow::Borrowed(units),
            Self::Wide(wide) => Cow::Owned(wide.to_vec()),
        }
    }

    pub(crate) fn len(self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
            Self::Wide(wide) => wide.len(),
        }
    }

    pub(crate) fn range(self, range: &core::ops::Range<u32>) -> Self {
        self.part(range.start, range.end.saturating_sub(range.start))
    }

    #[inline]
    pub(crate) fn part(self, start: u32, len: u32) -> Self {
        let bounds = |size: usize| {
            let begin = (start as usize).min(size);
            let end = begin + (len as usize).min(size - begin);
            begin..end
        };
        match self {
            Self::Latin1(bytes) => Self::Latin1(&bytes[bounds(bytes.len())]),
            Self::Utf16(units) => Self::Utf16(&units[bounds(units.len())]),
            Self::Wide(wide) => Self::Wide(wide.part(start, len)),
        }
    }

    fn compare(self, other: Self) -> Ordering {
        let wide = |bytes: &'a [u8]| bytes.iter().map(|&byte| u16::from(byte));
        match (self, other) {
            (Self::Latin1(a), Self::Latin1(b)) => a.cmp(b),
            (Self::Utf16(a), Self::Utf16(b)) => a.cmp(b),
            (Self::Wide(a), Self::Wide(b)) => a.cmp_wide(b),
            (Self::Latin1(a), Self::Utf16(b)) => wide(a).cmp(b.iter().copied()),
            (Self::Utf16(a), Self::Latin1(b)) => a.iter().copied().cmp(wide(b)),
            (Self::Latin1(a), Self::Wide(b)) => b.cmp_latin1(a).reverse(),
            (Self::Wide(a), Self::Latin1(b)) => a.cmp_latin1(b),
            (Self::Utf16(a), Self::Wide(b)) => b.cmp_utf16(a).reverse(),
            (Self::Wide(a), Self::Utf16(b)) => a.cmp_utf16(b),
        }
    }

    pub(crate) fn eq_text(self, other: Self) -> bool {
        match (self, other) {
            (Self::Latin1(a), Self::Latin1(b)) => a == b,
            (Self::Utf16(a), Self::Utf16(b)) => a == b,
            (Self::Wide(a), Self::Wide(b)) => a.eq_wide(b),
            (Self::Latin1(a), Self::Utf16(b)) => {
                a.iter().map(|&c| u16::from(c)).eq(b.iter().copied())
            }
            (Self::Utf16(a), Self::Latin1(b)) => {
                a.iter().copied().eq(b.iter().map(|&c| u16::from(c)))
            }
            (Self::Latin1(a), Self::Wide(b)) => a.len() == b.len() && b.eq_latin1(0, a),
            (Self::Wide(a), Self::Latin1(b)) => a.len() == b.len() && a.eq_latin1(0, b),
            (Self::Utf16(a), Self::Wide(b)) => a.len() == b.len() && b.eq_utf16(0, a),
            (Self::Wide(a), Self::Utf16(b)) => a.len() == b.len() && a.eq_utf16(0, b),
        }
    }
}

/// Source text prepared for `eval`: either a `SourceText` shared with a flat long ASCII JS
/// string, or an owned copy for ropes, short strings, partial slices, and non-ASCII inputs.
pub(crate) enum EvalSource {
    Shared(SourceText),
    Owned(String),
}

impl EvalSource {
    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Shared(text) => text,
            Self::Owned(text) => text,
        }
    }
}

/// Holds a string's UTF-8 text across a parse that allocates new strings in the arena.
/// Long ASCII strings lend their owned buffer in place instead of copying the input.
pub(crate) enum TakenText {
    Static(&'static str),
    Short {
        len: u8,
        bytes: [u8; SHORT],
    },
    Taken {
        owner: StringId,
        text: Box<str>,
        start: usize,
        end: usize,
    },
    Shared {
        text: SourceText,
        start: usize,
        end: usize,
    },
    Owned(String),
}

impl TakenText {
    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Static(text) => text,
            Self::Short { len, bytes } => {
                let slice = bytes.get(..usize::from(*len)).unwrap_or(bytes);
                core::str::from_utf8(slice).unwrap_or_default()
            }
            Self::Taken {
                text, start, end, ..
            } => text.get(*start..*end).unwrap_or_default(),
            Self::Shared { text, start, end } => text.get(*start..*end).unwrap_or(""),
            Self::Owned(text) => text,
        }
    }
}

impl StringArena {
    #[inline]
    pub(crate) fn shared_text(&self, slot: u32) -> Option<&str> {
        self.shared.get(slot as usize)?.as_deref().map(Box::as_ref)
    }

    fn shared_unit(&self, slot: u32, index: u32) -> Option<u16> {
        self.shared_text(slot)?
            .as_bytes()
            .get(index as usize)
            .copied()
            .map(u16::from)
    }

    pub(super) fn shared_slice(&self, slot: u32, begin: usize, end: usize) -> Option<JsStringData> {
        self.shared_text(slot)?
            .get(begin..end)
            .map(JsStringData::from_ascii)
    }

    pub(super) fn append_shared(&self, out: &mut Vec<u16>, slot: u32, start: u32, len: u32) {
        let Some(text) = self.shared_text(slot) else {
            return;
        };
        let bytes = text.as_bytes();
        out.extend(
            super::clip(bytes, start, len)
                .iter()
                .map(|&byte| u16::from(byte)),
        );
    }

    #[inline]
    pub(crate) fn buffer_bytes(&self, slot: u32) -> Option<&[u8]> {
        self.buffers.get(slot as usize)?.as_deref()
    }

    #[inline]
    pub(crate) fn buffer_byte(&self, slot: u32, index: usize) -> Option<u8> {
        self.buffer_bytes(slot)?.get(index).copied()
    }

    fn buffer_unit(&self, slot: u32, index: u32) -> Option<u16> {
        self.buffer_byte(slot, index as usize).map(u16::from)
    }

    pub(super) fn buffer_slice(&self, slot: u32, begin: usize, end: usize) -> Option<JsStringData> {
        self.buffer_bytes(slot)?
            .get(begin..end)
            .map(|s| super::build::latin1_kind(s.to_vec()))
    }

    pub(super) fn append_buffer(&self, out: &mut Vec<u16>, slot: u32, start: u32, len: u32) {
        if let Some(bytes) = self.buffer_bytes(slot) {
            out.extend(super::clip(bytes, start, len).iter().map(|&b| u16::from(b)));
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shared(&self, id: StringId) -> bool {
        matches!(
            self.get(id),
            Some(JsStringData::Slice {
                parent: StringId::EMPTY,
                ..
            })
        )
    }

    pub(super) fn single_ascii_id(&self, data: &JsStringData, index: usize) -> Option<StringId> {
        let byte = match data {
            JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. } => {
                *data.ascii_bytes()?.get(index)?
            }
            JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                *self.shared_text(*start)?.as_bytes().get(index)?
            }
            JsStringData::Latin1 { bytes, .. } => *bytes.get(index)?,
            JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                *self.buffer_bytes(*start)?.get(index)?
            }
            JsStringData::Slice {
                parent, start, len, ..
            } if *parent == NURSERY_PARENT => *self.nursery_bytes(*start, *len)?.get(index)?,
            JsStringData::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                let unit = self.wide_unit(*start, index as u32)?;
                (unit < 128).then_some(unit as u8)?
            }
            _ => return None,
        };
        (byte < 128).then_some(StringId(u32::from(byte) + 1))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn sweep_shared(
        &mut self,
        full: bool,
        outlived: &mut dyn FnMut(SourceText),
    ) -> usize {
        let Self {
            dynamic,
            shared,
            buffers,
            buffer_free,
            wide,
            ..
        } = self;
        dynamic.sweep(full, |data| {
            if let JsStringData::Slice { parent, start, .. } = data {
                match parent {
                    StringId::EMPTY => free_shared(shared, start, outlived),
                    BUFFER_PARENT => free_buffer(buffers, buffer_free, start),
                    WIDE_PARENT => super::wide::free_wide_blocks(wide, start),
                    _ => {}
                }
            }
        })
    }

    /// The characters of a string whose text is in one piece, or `None` for a rope.
    #[inline]
    pub(crate) fn text(&self, id: StringId) -> Option<Text<'_>> {
        if !id.is_gc_managed() {
            return Self::static_latin1(id).map(Text::Latin1);
        }
        self.data_text(self.get(id)?)
    }

    #[inline(always)]
    pub(super) fn data_text<'a>(&'a self, data: &'a JsStringData) -> Option<Text<'a>> {
        match data {
            JsStringData::AsciiShort { hi, bytes, .. } => Some(Text::Latin1(
                bytes.get(..usize::from(*hi >> 4)).unwrap_or(bytes),
            )),
            JsStringData::AsciiLong { text, .. } => Some(Text::Latin1(text.as_bytes())),
            JsStringData::Latin1 { bytes, .. } => Some(Text::Latin1(bytes)),
            JsStringData::Utf16 { units, .. } => Some(Text::Utf16(units)),
            JsStringData::Slice { .. } | JsStringData::Rope { .. } => self.data_text_cold(data),
        }
    }

    #[cold]
    #[inline(never)]
    fn data_text_cold<'a>(&'a self, data: &'a JsStringData) -> Option<Text<'a>> {
        match data {
            JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                Some(Text::Latin1(self.shared_text(*start)?.as_bytes()))
            }
            JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                Some(Text::Latin1(self.buffer_bytes(*start)?))
            }
            JsStringData::Slice {
                parent, start, len, ..
            } if *parent == NURSERY_PARENT => Some(Text::Latin1(self.nursery_bytes(*start, *len)?)),
            JsStringData::Slice {
                parent, start, len, ..
            } if *parent == WIDE_PARENT => Some(Text::Wide(self.wide_slice_view(*start, 0, *len)?)),
            JsStringData::Slice {
                parent, start, len, ..
            } => Some(self.text(*parent)?.part(*start, *len)),
            _ => None,
        }
    }

    /// Whether `id` must be flattened before `text` returns its characters.
    #[inline]
    pub(crate) fn needs_flatten(&self, id: StringId) -> bool {
        match self.get(id) {
            Some(JsStringData::Rope { .. }) => true,
            Some(JsStringData::Slice { parent, .. }) if parent.is_gc_managed() => {
                self.text(*parent).is_none()
            }
            _ => false,
        }
    }

    /// Returns the keyed hash for flat strings in one lookup, or `None` for cold paths.
    /// Reuses cached hashes when `seed` matches the arena seed so long keys hash once.
    #[inline(always)]
    fn hash_text_fast(&self, id: StringId, seed: u64) -> Option<u32> {
        match self.get(id)? {
            JsStringData::AsciiShort { hi, bytes, .. } => Some(super::ascii::hash_short_words(
                seed,
                bytes,
                u32::from(*hi >> 4),
            )),
            JsStringData::AsciiLong { hash, .. }
            | JsStringData::Latin1 { hash, .. }
            | JsStringData::Utf16 { hash, .. }
                if *hash != 0 && seed == self.seed =>
            {
                Some(*hash)
            }
            _ => None,
        }
    }

    /// Cold path for `hash_text`: flattens ropes and short ASCII slices, caches flat keyed hashes,
    /// and hashes long slices or un-flattenable ropes in place without copying.
    #[cold]
    #[inline(never)]
    fn hash_text_slow(&mut self, id: StringId, seed: u64) -> u32 {
        if !id.is_gc_managed() {
            return super::hash_static_seeded(seed, id);
        }
        let should_flatten = match self.get(id) {
            Some(JsStringData::Rope { .. }) => true,
            Some(JsStringData::Slice { parent, .. }) => {
                parent.is_gc_managed() && self.is_ascii(id) && self.len(id) as usize <= SHORT
            }
            _ => false,
        };
        if should_flatten {
            let _ = self.flatten_rope(id);
        }
        if matches!(self.get(id), Some(JsStringData::Rope { .. })) {
            return self.stream_hash_seeded(seed, id);
        }
        if let Some(data) = self.get(id) {
            if let JsStringData::AsciiShort { hi, bytes, .. } = data {
                return super::ascii::hash_short_words(seed, bytes, u32::from(*hi >> 4));
            }
            if seed == self.seed && data.stored_hash() != 0 {
                return data.stored_hash();
            }
            if let Some((hash, store)) = self.flat_hash(seed, data) {
                if store
                    && seed == self.seed
                    && let Some(raw) = Self::raw(id)
                    && let Some(slot) = self.dynamic.slot_mut(raw)
                {
                    slot.set_hash(hash);
                }
                return hash;
            }
        }
        if self.needs_flatten(id) {
            let _ = self.flatten_rope(id);
        }
        match self.text(id) {
            Some(Text::Latin1(bytes)) => super::hash_latin1_seeded(seed, bytes),
            Some(Text::Utf16(units)) => super::hash_units_seeded(seed, units),
            Some(Text::Wide(wide)) => super::hash_wide_slice_seeded(seed, wide),
            None => self.stream_hash_seeded(seed, id),
        }
    }

    /// Hashes `id` with `seed`, taking the inline flat path and spilling cold forms out of line.
    /// Keeping `ChunkCursor` in `stream_hash_seeded` keeps hot collection lookups stack-free.
    #[inline(always)]
    pub(crate) fn hash_text(&mut self, id: StringId, seed: u64) -> u32 {
        match self.hash_text_fast(id, seed) {
            Some(hash) => hash,
            None => self.hash_text_slow(id, seed),
        }
    }

    /// The characters of any string. Only a rope has to be put together for that, so a slice
    /// that is searched or converted does not turn into a copy of its text.
    #[inline]
    pub(crate) fn read(&mut self, id: StringId) -> Text<'_> {
        if self.needs_flatten(id) {
            let _ = self.flatten_rope(id);
        }
        self.text(id).unwrap_or(Text::EMPTY)
    }

    /// Reads `id` in place, returning a `RangeError` when its rope cannot be flattened.
    #[inline]
    pub(crate) fn try_read(&mut self, id: StringId) -> Result<Text<'_>, JsError> {
        if self.needs_flatten(id) {
            self.flatten_rope(id)?;
        }
        self.text(id).ok_or_else(super::invalid_string_length)
    }

    pub(crate) fn read_pair(&mut self, left: StringId, right: StringId) -> (Text<'_>, Text<'_>) {
        if self.needs_flatten(left) {
            let _ = self.flatten_rope(left);
        }
        if self.needs_flatten(right) {
            let _ = self.flatten_rope(right);
        }
        let a = self.text(left).unwrap_or(Text::EMPTY);
        let b = self.text(right).unwrap_or(Text::EMPTY);
        (a, b)
    }

    /// Reads two strings in place, returning a `RangeError` if either cannot be flattened.
    pub(crate) fn try_read_pair(
        &mut self,
        left: StringId,
        right: StringId,
    ) -> Result<(Text<'_>, Text<'_>), JsError> {
        if self.needs_flatten(left) {
            self.flatten_rope(left)?;
        }
        if self.needs_flatten(right) {
            self.flatten_rope(right)?;
        }
        let a = self.text(left).ok_or_else(super::invalid_string_length)?;
        let b = self.text(right).ok_or_else(super::invalid_string_length)?;
        Ok((a, b))
    }

    #[cold]
    #[inline(never)]
    fn flatten_rope(&mut self, id: StringId) -> Result<(), JsError> {
        self.try_flatten(id)
    }

    /// Streams the leaves of `id` inside `[start, end)` without flattening a rope.
    pub(crate) fn chunk_iter(&self, id: StringId, start: u32, end: u32) -> ChunkIter<'_> {
        ChunkIter::new(self, id, start, end, false)
    }

    /// Visits leaf chunks in order. With `dedup`, equal rope halves are visited once.
    pub(crate) fn for_each_chunk<R>(
        &self,
        id: StringId,
        dedup: bool,
        mut visit: impl FnMut(Text<'_>) -> ControlFlow<R>,
    ) -> ControlFlow<R> {
        for text in ChunkIter::new(self, id, 0, self.len(id), dedup) {
            if let ControlFlow::Break(value) = visit(text) {
                return ControlFlow::Break(value);
            }
        }
        ControlFlow::Continue(())
    }

    /// Reads one unit, walking shallow ropes in place and flattening deeper ones on demand.
    /// Avoiding eager flattening keeps short concatenated strings from copying on one-off reads.
    pub(crate) fn unit_at(&mut self, id: StringId, index: u32) -> Option<u16> {
        match self.text(id) {
            Some(Text::Latin1(bytes)) => bytes.get(index as usize).copied().map(u16::from),
            Some(Text::Utf16(units)) => units.get(index as usize).copied(),
            Some(Text::Wide(wide)) => wide.unit_at(index),
            None => self.code_unit_for_index(id, index),
        }
    }

    pub(crate) fn code_unit_at(&self, id: StringId, index: u32) -> Option<u16> {
        self.find_unit(id, index, u32::MAX).unwrap_or(None)
    }

    /// Flattens ropes of depth 2+ immediately and depth-1 ropes when a second index is read.
    /// Keeps one-off or repeated end reads cheap while avoiding repeated walks in loops.
    pub(crate) fn code_unit_for_index(&mut self, id: StringId, index: u32) -> Option<u16> {
        const DEEP: u32 = 2;
        if self.last_indexed_rope.0 == id && self.last_indexed_rope.1 != index {
            self.last_indexed_rope = (StringId::EMPTY, 0);
            self.flatten(id);
            return self.code_unit_at(id, index);
        }
        match self.find_unit(id, index, DEEP) {
            Some(unit) => {
                self.last_indexed_rope = (id, index);
                unit
            }
            None => {
                self.flatten(id);
                self.code_unit_at(id, index)
            }
        }
    }

    /// Returns `None` when the unit is more than `steps` links away. It follows only the selected
    /// branch, so that a deep rope does not consume the native call stack.
    fn find_unit(&self, mut id: StringId, mut index: u32, steps: u32) -> Option<Option<u16>> {
        if index >= self.len(id) {
            return Some(None);
        }
        for _ in 0..steps {
            if !id.is_gc_managed() {
                let bytes = Self::static_latin1(id).unwrap_or(&[]);
                return Some(bytes.get(index as usize).copied().map(u16::from));
            }
            let Some(data) = self.get(id) else {
                return Some(None);
            };
            match data {
                data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                    let unit = data.ascii_bytes().and_then(|b| b.get(index as usize));
                    return Some(unit.copied().map(u16::from));
                }
                JsStringData::Latin1 { bytes, .. } => {
                    return Some(bytes.get(index as usize).copied().map(u16::from));
                }
                JsStringData::Utf16 { units, .. } => {
                    return Some(units.get(index as usize).copied());
                }
                JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    return Some(self.shared_unit(*start, index));
                }
                JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                    return Some(self.buffer_unit(*start, index));
                }
                JsStringData::Slice {
                    parent, start, len, ..
                } if *parent == NURSERY_PARENT => {
                    return Some(
                        self.nursery_bytes(*start, *len)?
                            .get(index as usize)
                            .copied()
                            .map(u16::from),
                    );
                }
                JsStringData::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                    return Some(self.wide_unit(*start, index));
                }
                JsStringData::Slice { parent, start, .. } => {
                    index += *start;
                    id = *parent;
                }
                JsStringData::Rope { left, right, .. } => {
                    let split = self.len(*left);
                    if index < split {
                        id = *left;
                    } else {
                        index -= split;
                        id = *right;
                    }
                }
            }
        }
        None
    }

    pub(crate) fn next_code_point(&mut self, id: StringId, index: u32) -> Option<(StringId, u32)> {
        let first = self.unit_at(id, index)?;
        if (0xD800..=0xDBFF).contains(&first)
            && let Some(second) = self.code_unit_at(id, index + 1)
            && (0xDC00..=0xDFFF).contains(&second)
        {
            return Some((self.intern_utf16(&[first, second]), index + 2));
        }
        let piece = if let Ok(byte) = u8::try_from(first) {
            self.intern_latin1(&[byte])
        } else {
            self.intern_utf16(&[first])
        };
        Some((piece, index + 1))
    }

    /// The string of the ASCII character at `index`, which exists already. Everything that is
    /// more than a look, such as a rope or another character, returns `None`.
    #[inline]
    pub(crate) fn ascii_char(&self, id: StringId, index: u32) -> Option<StringId> {
        let unit = match self.text(id)? {
            Text::Latin1(bytes) => u16::from(*bytes.get(index as usize)?),
            Text::Utf16(units) => *units.get(index as usize)?,
            Text::Wide(wide) => wide.unit_at(index)?,
        };
        (unit < 128).then_some(StringId(u32::from(unit) + 1))
    }

    /// Runs `read` on the string as Rust text. Numbers are parsed out of short ASCII strings all
    /// the time, and copying those would cost more than the parsing.
    pub(crate) fn with_text<T>(&self, id: StringId, read: impl FnOnce(&str) -> T) -> T {
        match self.ascii_text(id) {
            Some(text) => read(text),
            None => read(&self.to_rust_string_lossy(id)),
        }
    }

    /// Runs `read` on the string as Rust text, reporting the `RangeError` when a rope cannot
    /// be materialized.
    pub(crate) fn try_with_text<T>(
        &self,
        id: StringId,
        read: impl FnOnce(&str) -> T,
    ) -> Result<T, JsError> {
        match self.ascii_text(id) {
            Some(text) => Ok(read(text)),
            None => Ok(read(&self.try_to_rust_string_lossy(id)?)),
        }
    }

    /// The text of the string as the name of a property, which keeps lone surrogates.
    #[optimize(size)]
    pub(crate) fn name_text(&self, id: StringId) -> String {
        if self.is_ascii(id) {
            return self.to_rust_string_lossy(id);
        }
        names::from_units(&self.code_units(id))
    }

    /// The string that has the characters of a name.
    pub(crate) fn intern_name(&mut self, name: &str) -> StringId {
        if names::has_stand_in(name) {
            return self.intern_utf16(&names::to_units(name));
        }
        self.intern_str(name)
    }

    fn static_str(id: StringId) -> &'static str {
        if id.0 == 0 || id.0 > STATIC_LAST_ID {
            return "";
        }
        let index = (id.0 - 1) as usize;
        STATIC_TEXT.get(index..=index).unwrap_or("")
    }

    fn take_ascii_slice(&mut self, owner: StringId, start: usize, len: usize) -> Option<TakenText> {
        let raw = Self::raw(owner)?;
        if let Some(JsStringData::Slice {
            parent: StringId::EMPTY,
            start: slot,
            ..
        }) = self.get(owner)
        {
            let text = self.shared.get(*slot as usize)?.as_ref()?;
            let begin = start.min(text.len());
            let end = begin.saturating_add(len).min(text.len());
            return Some(TakenText::Shared {
                text: Arc::clone(text),
                start: begin,
                end,
            });
        }
        self.dynamic.revise(raw, |data| match data {
            JsStringData::AsciiLong { text, .. } => {
                let owned = core::mem::take(text);
                let begin = start.min(owned.len());
                let end = begin.saturating_add(len).min(owned.len());
                Some(TakenText::Taken {
                    owner,
                    text: owned,
                    start: begin,
                    end,
                })
            }
            JsStringData::AsciiShort { hi, bytes, .. } => {
                let raw_bytes = bytes.get(..usize::from(*hi >> 4)).unwrap_or(bytes);
                let begin = start.min(raw_bytes.len());
                let end = begin.saturating_add(len).min(raw_bytes.len());
                let slice = &raw_bytes[begin..end];
                let mut short = [0u8; SHORT];
                short[..slice.len()].copy_from_slice(slice);
                Some(TakenText::Short {
                    len: slice.len() as u8,
                    bytes: short,
                })
            }
            _ => None,
        })?
    }

    /// Extracts `id` for parsing without copying ASCII strings; pair with `restore_parse_text`.
    /// Non-ASCII strings fall back to `name_text` because Latin-1 and UTF-16 are not UTF-8.
    pub(crate) fn take_parse_text(&mut self, id: StringId) -> TakenText {
        self.try_take_parse_text(id)
            .unwrap_or_else(|_| TakenText::Owned(self.name_text(id)))
    }

    /// Extracts `id` for parsing, reporting the `RangeError` when a rope cannot be flattened
    /// or copied.
    pub(crate) fn try_take_parse_text(&mut self, id: StringId) -> Result<TakenText, JsError> {
        if !id.is_gc_managed() {
            return Ok(TakenText::Static(Self::static_str(id)));
        }
        if let Some(len) = self.get(id).and_then(|data| match data {
            JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. } => {
                Some(data.len() as usize)
            }
            JsStringData::Slice {
                parent: StringId::EMPTY,
                len,
                ..
            } => Some(*len as usize),
            _ => None,
        }) && let Some(taken) = self.take_ascii_slice(id, 0, len)
        {
            return Ok(taken);
        }
        if !self.is_ascii(id) {
            return Ok(TakenText::Owned(names::from_units(
                &self.try_code_units(id)?,
            )));
        }
        let (root, offset, len) = self.try_resolve_flat(id)?;
        if !root.is_gc_managed() {
            let text = Self::static_str(root);
            let begin = (offset as usize).min(text.len());
            let end = begin.saturating_add(len as usize).min(text.len());
            return Ok(TakenText::Static(&text[begin..end]));
        }
        if let Some(taken) = self.take_ascii_slice(root, offset as usize, len as usize) {
            return Ok(taken);
        }
        Ok(TakenText::Owned(self.try_to_rust_string_lossy(id)?))
    }

    /// Restores a long ASCII buffer moved out by `take_parse_text` and refreshes GC growth checks.
    /// Must run before returning or invoking user JS so the original string stays observable.
    pub(crate) fn restore_parse_text(&mut self, taken: TakenText) {
        let TakenText::Taken { owner, text, .. } = taken else {
            return;
        };
        let Some(raw) = Self::raw(owner) else {
            return;
        };
        self.dynamic.revise(raw, |data| {
            if let JsStringData::AsciiLong { text: slot, .. } = data {
                *slot = text;
            }
        });
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
    }

    /// Returns the string as ASCII text when no copy is needed for that. Other Latin-1 text
    /// stays out: its bytes can happen to be valid UTF-8 for different characters.
    pub(crate) fn ascii_text(&self, id: StringId) -> Option<&str> {
        let (root, part) = match self.get(id) {
            Some(JsStringData::Slice {
                parent, start, len, ..
            }) if parent.is_gc_managed() => {
                (*parent, *start as usize..*start as usize + *len as usize)
            }
            _ => (id, 0..self.len(id) as usize),
        };
        match self.get(root) {
            Some(data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })) => {
                return data.ascii_str_range(part);
            }
            Some(JsStringData::Slice { parent, start, .. }) if *parent == StringId::EMPTY => {
                return self.shared_text(*start)?.get(part);
            }
            _ => {}
        }
        match self.text(id)? {
            Text::Latin1(bytes) if bytes.is_ascii() => core::str::from_utf8(bytes).ok(),
            _ => None,
        }
    }

    fn share_eval_target(&self, id: StringId) -> Option<StringId> {
        match self.get(id) {
            Some(JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => Some(id),
            Some(JsStringData::Slice {
                parent: StringId::EMPTY,
                ..
            }) => Some(id),
            Some(JsStringData::Slice {
                parent, start, len, ..
            }) if *start == 0 && *len == self.len(*parent) => matches!(
                self.get(*parent),
                Some(JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })
                    | Some(JsStringData::Slice {
                        parent: StringId::EMPTY,
                        ..
                    })
            )
            .then_some(*parent),
            _ => None,
        }
    }

    /// Reports whether `id` is an already-flat long ASCII string (or full slice of one) that
    /// `share_eval_source` will promote in place rather than copying into `EvalSource::Owned`.
    pub(crate) fn can_share_eval_source(&self, id: StringId) -> bool {
        let Some(owner) = self.share_eval_target(id) else {
            return false;
        };
        match self.get(owner) {
            Some(JsStringData::AsciiLong { text, .. }) => text.len() > SHORT,
            Some(JsStringData::Slice { parent, .. }) => *parent == StringId::EMPTY,
            _ => false,
        }
    }

    /// Returns `(source, decode_surrogates)` for `eval`. Long flat ASCII strings promote in place
    /// into `self.shared`; ropes and other strings copy into `Owned` without mutating the arena.
    pub(crate) fn share_eval_source(&mut self, id: StringId) -> (EvalSource, bool) {
        if let Some(owner) = self.share_eval_target(id)
            && let Some(raw) = Self::raw(owner)
        {
            let Self {
                dynamic, shared, ..
            } = self;
            if let Some(Some(text)) = dynamic.revise(raw, |data| match data {
                JsStringData::Slice {
                    parent: StringId::EMPTY,
                    start,
                    ..
                } => shared
                    .get(*start as usize)
                    .and_then(Option::as_ref)
                    .map(Arc::clone),
                JsStringData::AsciiLong { text, .. } => {
                    if text.len() <= SHORT {
                        return None;
                    }
                    let owned = core::mem::take(text);
                    let len = owned.len() as u32;
                    let atom = data.atom_raw();
                    let arc: SourceText = Arc::new(owned);
                    let slot = alloc_shared_slot(shared, Arc::clone(&arc));
                    let mut slice = JsStringData::slice(StringId::EMPTY, slot, len, true, false);
                    slice.set_atom_raw(atom);
                    *data = slice;
                    Some(arc)
                }
                _ => None,
            }) {
                return (EvalSource::Shared(text), false);
            }
        }
        let (text, decode_surrogates) = crate::parser::string_source(self, id);
        (EvalSource::Owned(text), decode_surrogates)
    }

    /// Runs `read` on the string as UTF-8, to find the name that it stands for. A script often
    /// joins a key right before its use, and to flatten that takes three allocations.
    #[inline]
    pub(crate) fn with_key_text<T>(&self, id: StringId, read: impl FnOnce(&[u8]) -> T) -> T {
        match self.flat_ascii(id) {
            Some(text) => read(text),
            None => self.with_joined_text(id, read),
        }
    }

    #[optimize(size)]
    fn with_joined_text<T>(&self, id: StringId, read: impl FnOnce(&[u8]) -> T) -> T {
        let mut buffer = [0; 40];
        if let Some(copy) = buffer.get_mut(..self.len(id) as usize)
            && self.copy_ascii(id, copy).is_some()
        {
            return read(copy);
        }
        read(self.name_text(id).as_bytes())
    }

    /// The bytes of a string that is ASCII and in one piece.
    #[inline(always)]
    fn flat_ascii(&self, id: StringId) -> Option<&[u8]> {
        if let Some(bytes) = self.get(id).and_then(JsStringData::ascii_bytes) {
            return Some(bytes);
        }
        match self.text(id)? {
            Text::Latin1(bytes) if bytes.is_ascii() => Some(bytes),
            _ => None,
        }
    }

    /// Fills `out`, which has the length of the string. A rope has no empty parts, so this
    /// cannot call itself more often than there are characters.
    #[optimize(size)]
    pub(crate) fn copy_ascii(&self, id: StringId, out: &mut [u8]) -> Option<()> {
        if let Some(text) = self.flat_ascii(id) {
            if text.len() != out.len() {
                return None;
            }
            out.copy_from_slice(text);
            return Some(());
        }
        let Some(JsStringData::Rope { left, right, .. }) = self.get(id) else {
            return None;
        };
        let (start, end) = out.split_at_mut_checked(self.len(*left) as usize)?;
        self.copy_ascii(*left, start)?;
        self.copy_ascii(*right, end)
    }

    #[inline]
    pub(crate) fn same_text(&self, left: StringId, right: StringId) -> bool {
        if left == right {
            return true;
        }
        if !left.is_gc_managed() && !right.is_gc_managed() {
            return false;
        }
        let (a, b) = match (left.is_gc_managed(), right.is_gc_managed()) {
            (true, true) => {
                let (Some(a), Some(b)) = (self.get(left), self.get(right)) else {
                    return self.get(left).is_none() && self.get(right).is_none();
                };
                if let (
                    JsStringData::AsciiShort {
                        hi: ah, bytes: ab, ..
                    },
                    JsStringData::AsciiShort {
                        hi: bh, bytes: bb, ..
                    },
                ) = (a, b)
                {
                    return super::ascii::short_eq(*ah, ab, *bh, bb);
                }
                let (ah, bh) = (a.stored_hash(), b.stored_hash());
                if ah != 0 && bh != 0 && ah != bh {
                    return false;
                }
                if a.len() != b.len() {
                    return false;
                }
                (self.data_text(a), self.data_text(b))
            }
            (false, true) => {
                let static_text = Self::static_latin1(left).unwrap_or(&[]);
                let Some(b) = self.get(right) else {
                    return static_text.is_empty();
                };
                if b.len() as usize != static_text.len() {
                    return false;
                }
                (Some(Text::Latin1(static_text)), self.data_text(b))
            }
            (true, false) => {
                let static_text = Self::static_latin1(right).unwrap_or(&[]);
                let Some(a) = self.get(left) else {
                    return static_text.is_empty();
                };
                if a.len() as usize != static_text.len() {
                    return false;
                }
                (self.data_text(a), Some(Text::Latin1(static_text)))
            }
            (false, false) => return false,
        };
        match (a, b) {
            (Some(a), Some(b)) => a.eq_text(b),
            _ => self.same_text_rope(left, right),
        }
    }

    #[cold]
    #[inline(never)]
    fn same_text_rope(&self, left: StringId, right: StringId) -> bool {
        let mut lc = ChunkCursor::new(self, left, 0, self.len(left));
        let mut rc = ChunkCursor::new(self, right, 0, self.len(right));
        lc.eq_units(&mut rc)
    }

    /// Orders two strings by UTF-16 code units, as the relational operators do.
    pub(crate) fn compare(&self, left: StringId, right: StringId) -> Ordering {
        if left == right {
            return Ordering::Equal;
        }
        if !left.is_gc_managed() && !right.is_gc_managed() {
            return left.0.cmp(&right.0);
        }
        if let (Some(a), Some(b)) = (self.get(left), self.get(right))
            && let Some(ord) = super::ascii::compare_flat(a, b)
        {
            return ord;
        }
        match (self.text(left), self.text(right)) {
            (Some(a), Some(b)) => a.compare(b),
            _ => {
                let mut lc = ChunkCursor::new(self, left, 0, self.len(left));
                let mut rc = ChunkCursor::new(self, right, 0, self.len(right));
                lc.cmp_units(&mut rc)
            }
        }
    }
}

impl StringArena {
    /// Code for `eval` is long and nearly all of it is ASCII, which is UTF-8 already.
    /// Returns `None` for text that is stored as UTF-16.
    #[optimize(size)]
    pub(crate) fn latin1_to_utf8(&self, id: StringId) -> Option<String> {
        let bytes = self.latin1_bytes(id)?;
        let others = bytes.iter().filter(|byte| !byte.is_ascii()).count();
        if others == 0 {
            return String::from_utf8(bytes).ok();
        }
        let mut out = String::with_capacity(bytes.len() + others);
        for part in bytes.chunks(64) {
            match core::str::from_utf8(part) {
                Ok(text) if part.is_ascii() => out.push_str(text),
                _ => out.extend(part.iter().copied().map(char::from)),
            }
        }
        Some(out)
    }

    /// Returns `None` for text that is stored as UTF-16.
    /// Equal halves are copied once: doubling a string can stack thousands of them.
    pub(crate) fn push_latin1_into(&self, id: StringId, out: &mut Vec<u8>) -> bool {
        let mut stack: SmallVec<[Piece; 16]> = smallvec![Piece::Text(id)];
        while let Some(piece) = stack.pop() {
            let current = match piece {
                Piece::Text(current) => current,
                Piece::Repeat(start) => {
                    out.extend_from_within(start..);
                    continue;
                }
            };
            match (self.text(current), self.pending_of(current)) {
                (Some(Text::Latin1(bytes)), _) => out.extend_from_slice(bytes),
                (None, Pending::Rope(left, right)) => {
                    stack.push(if left == right {
                        Piece::Repeat(out.len())
                    } else {
                        Piece::Text(right)
                    });
                    stack.push(Piece::Text(left));
                }
                _ => return false,
            }
        }
        true
    }

    #[optimize(size)]
    pub(super) fn try_latin1_bytes(&self, id: StringId) -> Result<Option<Vec<u8>>, JsError> {
        if self.is_utf16(id) {
            return Ok(None);
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(self.len(id) as usize).is_err() {
            return Err(super::invalid_string_length());
        }
        if !self.push_latin1_into(id, &mut out) {
            return Ok(None);
        }
        Ok(Some(out))
    }

    pub(super) fn latin1_bytes(&self, id: StringId) -> Option<Vec<u8>> {
        self.try_latin1_bytes(id).ok().flatten()
    }
}

/// Streams rope leaves inside a code-unit range without flattening the rope.
pub(crate) struct ChunkIter<'a> {
    arena: &'a StringArena,
    stack: SmallVec<[(StringId, u32, u32); 32]>,
    dedup: bool,
}

impl<'a> ChunkIter<'a> {
    fn new(arena: &'a StringArena, id: StringId, start: u32, end: u32, dedup: bool) -> Self {
        let mut stack = SmallVec::new();
        stack.push((id, start, end));
        Self {
            arena,
            stack,
            dedup,
        }
    }
}

impl<'a> Iterator for ChunkIter<'a> {
    type Item = Text<'a>;

    fn next(&mut self) -> Option<Text<'a>> {
        let arena = self.arena;
        loop {
            let (id, from, to) = self.stack.pop()?;
            let len = arena.len(id);
            let start = from.min(len);
            let end = to.min(len);
            if start >= end {
                continue;
            }
            if let Some(text) = arena.text(id) {
                return Some(text.part(start, end - start));
            }
            match arena.get(id) {
                Some(JsStringData::Rope { left, right, .. }) => {
                    let split = arena.len(*left);
                    if self.dedup && left == right && start == 0 && end == len {
                        self.stack.push((*left, 0, split));
                        continue;
                    }
                    if end > split {
                        self.stack
                            .push((*right, start.saturating_sub(split), end - split));
                    }
                    if start < split {
                        self.stack.push((*left, start, end.min(split)));
                    }
                }
                Some(JsStringData::Slice {
                    parent,
                    start: base,
                    ..
                }) => {
                    self.stack.push((
                        *parent,
                        base.saturating_add(start),
                        base.saturating_add(end),
                    ));
                }
                _ => {}
            }
        }
    }
}

/// Reads code units from a chunk stream, one leaf at a time.
pub(crate) struct ChunkCursor<'a> {
    iter: ChunkIter<'a>,
    chunk: Option<Text<'a>>,
    at: usize,
}

impl<'a> ChunkCursor<'a> {
    pub(crate) fn new(arena: &'a StringArena, id: StringId, start: u32, end: u32) -> Self {
        Self {
            iter: arena.chunk_iter(id, start, end),
            chunk: None,
            at: 0,
        }
    }

    #[optimize(size)]
    pub(crate) fn next_unit(&mut self) -> Option<u16> {
        loop {
            let text = match self.chunk {
                Some(text) => text,
                None => {
                    self.chunk = self.iter.next();
                    self.at = 0;
                    self.chunk?
                }
            };
            if self.at >= text.len() {
                self.chunk = None;
                continue;
            }
            let unit = match text {
                Text::Latin1(bytes) => u16::from(bytes[self.at]),
                Text::Utf16(units) => units[self.at],
                Text::Wide(wide) => wide.unit_at(self.at as u32)?,
            };
            self.at += 1;
            if self.at >= text.len() {
                self.chunk = None;
            }
            return Some(unit);
        }
    }
    fn peek_chunk(&mut self) -> Option<Text<'a>> {
        while self.chunk.is_none() {
            let next = self.iter.next()?;
            if next.len() > 0 {
                self.chunk = Some(next);
                self.at = 0;
            }
        }
        let text = self.chunk?;
        Some(text.part(self.at as u32, (text.len() - self.at) as u32))
    }

    fn advance(&mut self, count: usize) {
        self.at += count;
        if self.chunk.is_some_and(|text| self.at >= text.len()) {
            self.chunk = None;
            self.at = 0;
        }
    }

    fn next_chunk_pair(&mut self, other: &mut Self) -> (Option<Text<'a>>, Option<Text<'a>>) {
        while self.chunk.is_none()
            && other.chunk.is_none()
            && let (Some(&a), Some(&b)) = (self.iter.stack.last(), other.iter.stack.last())
            && a == b
        {
            self.iter.stack.pop();
            other.iter.stack.pop();
        }
        (self.peek_chunk(), other.peek_chunk())
    }

    pub(crate) fn eq_units(&mut self, other: &mut Self) -> bool {
        self.cmp_units(other) == Ordering::Equal
    }

    pub(crate) fn cmp_units(&mut self, other: &mut Self) -> Ordering {
        loop {
            match self.next_chunk_pair(other) {
                (Some(a), Some(b)) => {
                    let take = a.len().min(b.len());
                    let ord = a.part(0, take as u32).compare(b.part(0, take as u32));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    self.advance(take);
                    other.advance(take);
                }
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
                (None, None) => return Ordering::Equal,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn arena_with_samples() -> (StringArena, Vec<StringId>) {
        let mut arena = StringArena::new();
        let ascii = arena.intern_latin1(b"xxabcyy");
        let latin = arena.intern_latin1(b"\xC3\xA9t\xE9");
        let wide = arena.intern_utf16(&[0x61, 0x62, 0x63, 0x0394, 0xD83D, 0xDE00]);
        let narrow_as_wide = arena.intern_utf16(&[0x61, 0x62, 0x63]);
        let abc = arena.slice(ascii, 2, 3);
        let bc = arena.slice(abc, 1, 2);
        let wide_abc = arena.slice(wide, 0, 3);
        let tail = arena.slice(wide, 3, 3);
        let rope = arena.rope(abc, latin);
        let same_rope = arena.rope(wide_abc, latin);
        let single = arena.slice(ascii, 2, 1);
        let samples = vec![
            StringId::EMPTY,
            single,
            ascii,
            latin,
            wide,
            narrow_as_wide,
            abc,
            bc,
            wide_abc,
            tail,
            rope,
            same_rope,
            StringId(1 + 97),
        ];
        (arena, samples)
    }

    #[test]
    fn reading_in_place_agrees_with_copied_code_units() {
        let (arena, samples) = arena_with_samples();
        for &a in &samples {
            for &b in &samples {
                let (left, right) = (arena.code_units(a), arena.code_units(b));
                assert_eq!(
                    arena.same_text(a, b),
                    left == right,
                    "{left:?} == {right:?}"
                );
                assert_eq!(
                    arena.compare(a, b),
                    left.cmp(&right),
                    "{left:?} <=> {right:?}"
                );
            }
            if let Some(text) = arena.ascii_text(a) {
                assert_eq!(text, arena.to_rust_string_lossy(a));
            }
        }
    }

    #[test]
    fn same_text_rejects_static_length_and_wide_mismatches() {
        let mut arena = StringArena::new();
        let static_a = StringId(1 + 97);
        let four = arena.literal(&[0x61, 0x62, 0x63, 0x64]);
        let delta = arena.intern_utf16(&[0x0394]);
        let xa = arena.intern_latin1(b"xa");
        let slice_a = arena.slice(xa, 1, 1);
        assert!(!arena.same_text(static_a, four));
        assert!(!arena.same_text(four, static_a));
        assert!(!arena.same_text(static_a, delta));
        assert!(!arena.same_text(delta, static_a));
        assert!(arena.same_text(static_a, slice_a));
    }

    #[test]
    fn short_ropes_are_read_through_a_buffer() {
        let (mut arena, samples) = arena_with_samples();
        let key = arena.intern_latin1(b"key");
        let digits = arena.intern_latin1(b"123");
        let mut rope = arena.rope(key, digits);
        let read = |arena: &StringArena, id| arena.with_key_text(id, <[u8]>::to_vec);
        assert_eq!(read(&arena, rope), b"key123");
        assert_eq!(arena.ascii_text(rope), None);
        rope = arena.rope(digits, rope);
        rope = arena.rope(rope, rope);
        assert_eq!(read(&arena, rope), b"123key123123key123");
        rope = arena.rope(rope, rope);
        rope = arena.rope(rope, rope);
        assert_eq!(read(&arena, rope), b"123key123123key123".repeat(4));
        for id in samples {
            assert_eq!(read(&arena, id), arena.name_text(id).as_bytes());
        }
    }

    fn rope_of_pieces(arena: &mut StringArena, pieces: usize) -> StringId {
        let first = arena.intern_latin1(b"aa");
        let mut rope = first;
        for index in 1..pieces {
            let unit = b'a' + index as u8;
            let leaf = arena.intern_latin1(&[unit, unit]);
            rope = arena.rope(rope, leaf);
        }
        rope
    }

    #[test]
    fn shallow_rope_unit_at_does_not_flatten_and_deep_rope_flattens() {
        let mut arena = StringArena::new();
        let shallow = rope_of_pieces(&mut arena, 2);
        assert_eq!(arena.unit_at(shallow, 0), Some(u16::from(b'a')));
        assert!(matches!(arena.pending_of(shallow), Pending::Rope(..)));
        assert_eq!(arena.unit_at(shallow, 3), Some(u16::from(b'b')));
        assert!(!matches!(arena.pending_of(shallow), Pending::Rope(..)));
        assert_eq!(arena.unit_at(shallow, 4), None);
        let deep = rope_of_pieces(&mut arena, 3);
        assert_eq!(arena.unit_at(deep, 0), Some(u16::from(b'a')));
        assert!(!matches!(arena.pending_of(deep), Pending::Rope(..)));
    }

    #[test]
    fn latin1_bytes_that_look_like_utf8_are_not_read_as_ascii() {
        let mut arena = StringArena::new();
        let id = arena.intern_latin1(b"\xC3\xA9");
        assert_eq!(arena.ascii_text(id), None);
        assert_eq!(arena.to_rust_string_lossy(id), "\u{c3}\u{a9}");
    }
}
