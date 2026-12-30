// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{JsStringData, STATIC_LATIN1, StringArena, ascii, invalid_string_length};
use crate::builtins::regexp_cache::{advance_string_index, is_high_surrogate, is_low_surrogate};
use crate::compiler::bytecode::SourceText;
use crate::error::JsError;
use crate::value::StringId;

/// Verified ASCII byte slice (`< 0x80`) borrowed from string storage without `unsafe`.
/// Only constructed inside `string::view` from representations that enforce ASCII.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AsciiSlice<'a>(&'a [u8]);

impl<'a> AsciiSlice<'a> {
    #[inline(always)]
    pub(crate) fn as_bytes(self) -> &'a [u8] {
        self.0
    }

    #[inline(always)]
    pub(crate) fn len(self) -> usize {
        self.0.len()
    }
}

/// A string as the regular expression engines read it. Text outside ASCII is always UTF-16, so
/// that a match offset is a string index and never needs a translation pass.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TextView<'a> {
    Ascii(AsciiSlice<'a>),
    Wide(&'a [u16]),
}

impl TextView<'_> {
    /// Where a global loop resumes after an empty match. Unicode patterns must not restart in the
    /// middle of a surrogate pair.
    pub(crate) fn after_empty(self, index: u32, unicode: bool) -> u32 {
        match self {
            Self::Wide(units) if unicode => advance_string_index(units, index, true),
            _ => index.saturating_add(1),
        }
    }

    /// Where a unicode match starts when it is asked to start at `index`. A surrogate pair is one
    /// character, and regress runs off the front of a text that it enters halfway through one.
    pub(crate) fn character_start(self, index: usize) -> usize {
        let Self::Wide(units) = self else {
            return index;
        };
        match (index.checked_sub(1), units.get(index)) {
            (Some(before), Some(&unit))
                if is_low_surrogate(unit) && is_high_surrogate(units[before]) =>
            {
                before
            }
            _ => index,
        }
    }
}

/// The text of a string in the form the heap keeps it. A slice lends its range of the string it
/// was cut from, so no kind of string is copied or checked for this.
#[derive(Clone, Copy)]
enum Stored<'a> {
    Ascii(AsciiSlice<'a>),
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
    Wide(super::WideSlice<'a>),
}

pub(super) const STATIC_TEXT: &str = match core::str::from_utf8(&STATIC_LATIN1) {
    Ok(text) => text,
    Err(_) => "",
};

/// The last long string that had to be widened. A script that calls `exec` in a loop would
/// otherwise widen its whole subject for every match, which is quadratic in the subject.
#[derive(Clone, Debug)]
pub(super) struct ViewCache {
    id: StringId,
    units: Box<[u16]>,
}

impl Default for ViewCache {
    fn default() -> Self {
        Self {
            id: StringId::EMPTY,
            units: Box::default(),
        }
    }
}

impl ViewCache {
    /// Strings never change, so a copy is only wrong once its id names another string.
    /// The arena drops it when it frees this one.
    pub(super) fn id(&self) -> StringId {
        self.id
    }
}

/// Shorter text is widened on the stack, which costs less than keeping a copy of it. Skipping it
/// also stops short tokens from evicting the long subject they were cut from.
const CACHED_LENGTH: usize = 128;
pub(crate) const VIEW_CACHED_LEN: usize = CACHED_LENGTH;

/// Threshold above which a cached widened regex view is treated as large (1 MiB in UTF-16).
/// Medium subjects like 512 KiB stylesheets stay cached while multi-MiB views are evicted early.
const LARGE_VIEW_UNITS: usize = 512 * 1024;

/// Promoted `SourceText` slot table with an O(1) free list matching `alloc_buffer_slot`.
/// Trailing empty slots still pop on free so `is_empty()` keeps the fast GC sweep path.
#[derive(Clone, Debug, Default)]
pub(crate) struct SharedSlots {
    slots: Vec<Option<SourceText>>,
    free: Vec<u32>,
}

impl SharedSlots {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[inline]
    pub(super) fn get(&self, slot: usize) -> Option<&Option<SourceText>> {
        self.slots.get(slot)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.slots.capacity() + self.free.capacity()
    }
}

pub(super) fn alloc_shared_slot(shared: &mut SharedSlots, text: SourceText) -> u32 {
    while let Some(slot) = shared.free.pop() {
        if let Some(entry) = shared.slots.get_mut(slot as usize)
            && entry.is_none()
        {
            *entry = Some(text);
            return slot;
        }
    }
    let slot = shared.slots.len() as u32;
    shared.slots.push(Some(text));
    slot
}

pub(super) fn alloc_buffer_slot(
    buffers: &mut Vec<Option<Vec<u8>>>,
    free: &mut Vec<u32>,
    buf: Vec<u8>,
) -> u32 {
    if let Some(slot) = free.pop() {
        buffers[slot as usize] = Some(buf);
        return slot;
    }
    let slot = buffers.len() as u32;
    buffers.push(Some(buf));
    slot
}

/// Releases a promoted shared slot and reports it if compiled code still holds a reference.
/// Trailing empty slots are popped so `shared.is_empty()` restores the inlined fast sweep.
#[cold]
#[inline(never)]
pub(super) fn free_shared(
    shared: &mut SharedSlots,
    slot: u32,
    outlived: &mut dyn FnMut(SourceText),
) {
    if let Some(entry) = shared.slots.get_mut(slot as usize)
        && let Some(text) = entry.take()
        && Arc::strong_count(&text) > 1
    {
        outlived(text);
    }
    while shared.slots.last().is_some_and(Option::is_none) {
        shared.slots.pop();
    }
    if (slot as usize) < shared.slots.len() {
        shared.free.push(slot);
    }
    if shared.slots.is_empty() {
        shared.free.clear();
    }
}

/// Releases an owned tail-append buffer slot onto the free list in constant time.
/// Clearing both lists when no live buffers remain restores the fast sweep path.
#[cold]
#[inline(never)]
pub(super) fn free_buffer(buffers: &mut Vec<Option<Vec<u8>>>, free: &mut Vec<u32>, slot: u32) {
    if let Some(entry) = buffers.get_mut(slot as usize)
        && entry.is_some()
    {
        *entry = None;
        free.push(slot);
        if free.len() == buffers.len() {
            buffers.clear();
            free.clear();
        }
    }
}

impl StringArena {
    /// Builds a zero-allocation placeholder string arena for the static VM swap slot.
    /// Avoids allocating sentinel slots inside `dynamic` while the slot sits idle.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            dynamic: crate::heap::Arena::empty_placeholder(),
            compound: crate::heap::bits::BitSet::default(),
            shared: SharedSlots::default(),
            view: ViewCache::default(),
            literals: crate::collections::FxHashMap::default(),
            short_cache: super::short_cache::ShortCacheSlot::default(),
            text_places: super::text_places::TextPlaceSlot::empty(),
            call_limit: 0,
            max_string_units: 0,
            seed: 0,
            #[cfg(test)]
            max_total_bytes: 0,
            buffers: Vec::new(),
            buffer_free: Vec::new(),
            nursery: None,
            wide: None,
            last_indexed_rope: (StringId::EMPTY, 0),
            tail_unique: (StringId::EMPTY, 0),
            scratch: Vec::new(),
            unswept: None,
        }
    }

    #[inline(always)]
    pub(crate) fn has_cached_view(&self, id: StringId) -> bool {
        self.view.id == id
    }

    #[cfg(test)]
    pub(crate) fn view_is_empty(&self) -> bool {
        self.view.units.is_empty()
    }

    /// Drops a cached widened regex view of at least 1 MiB (512K UTF-16 units) so multi-MiB
    /// caches neither pin the cell table nor crowd low heap ahead of arena or slab allocations.
    #[inline]
    pub(crate) fn clear_large_view(&mut self) {
        if self.view.units.len() >= LARGE_VIEW_UNITS {
            self.view = ViewCache::default();
        }
    }

    #[cold]
    #[optimize(size)]
    fn clear_dead_caches(&mut self) {
        self.view = ViewCache::default();
        self.text_places.clear();
        if !self.is_settled(self.last_indexed_rope.0) {
            self.last_indexed_rope = (StringId::EMPTY, 0);
        }
        if !self.is_settled(self.tail_unique.0) {
            self.tail_unique = (StringId::EMPTY, 0);
        }
        self.forget_dead_literals();
        self.prune_dead_short_cache();
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn begin_sweep(&mut self, min_work: usize, mut outlived: impl FnMut(SourceText)) {
        self.evacuate_nursery(true);
        self.clear_dead_caches();
        if !self.shared.is_empty() || !self.buffers.is_empty() || self.wide.is_some() {
            self.sweep_shared(true, &mut outlived);
            return;
        }
        let work = self.dynamic.work_to_sweep();
        self.unswept = Some(Box::new(self.dynamic.start_sweep()));
        if work < min_work {
            self.sweep_some(usize::MAX);
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn sweep_some(&mut self, budget: usize) -> (usize, Option<usize>) {
        let unswept = self.unswept.as_deref_mut();
        let Some(sweep) = unswept else {
            return (0, Some(0));
        };
        let spent = self.dynamic.sweep_some(sweep, budget, true, drop);
        if !sweep.words.is_empty() {
            return (spent, None);
        }
        let sweep = self.unswept.take().expect("active sweep");
        (spent, Some(self.dynamic.finish_sweep(*sweep)))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn note_compound(&mut self, raw: u32, has_children: bool) {
        if has_children {
            self.compound.set_bit(raw);
        } else {
            self.compound.remove(raw);
        }
    }

    #[inline(always)]
    pub(crate) fn raw_id(id: StringId) -> Option<u32> {
        Self::raw(id)
    }

    #[inline(always)]
    pub(crate) fn mark_parts(&mut self) -> (&mut [u64], &[u64]) {
        (self.dynamic.clean_words_mut(), self.compound.words())
    }

    #[inline(always)]
    pub(crate) fn mark_flat_if_simple(&mut self, id: StringId) -> bool {
        let Some(slot) = Self::raw(id) else {
            return true;
        };
        let Some(word) = self.dynamic.clean_words_mut().get_mut((slot >> 6) as usize) else {
            return true;
        };
        let prev = *word;
        let bit = 1u64 << (slot & 63);
        if prev & bit != 0 {
            return true;
        }
        if !self.compound.is_empty() && self.compound.contains(slot) {
            return false;
        }
        *word = prev | bit;
        true
    }

    pub(crate) fn trim_compound(&mut self) {
        if !self.compound.is_empty() {
            self.compound.truncate(self.dynamic.slots_len() as usize);
        }
    }

    fn try_stored(&mut self, id: StringId) -> Result<Stored<'_>, JsError> {
        let (root, offset, len) = self.try_resolve_flat(id)?;
        let range = offset as usize..offset as usize + len as usize;
        let Some(data) = self.get(root) else {
            // The other strings are static. They are empty or one ASCII character, and their id
            // is the character plus one.
            let raw = root.0 as usize;
            let bytes = if raw == 0 {
                &[][..]
            } else {
                &STATIC_LATIN1[raw - 1..raw]
            };
            return Ok(Stored::Ascii(AsciiSlice(bytes)));
        };
        let stored = match data {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => data
                .ascii_bytes()
                .and_then(|bytes| bytes.get(range))
                .map(|b| Stored::Ascii(AsciiSlice(b))),
            JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => self
                .shared_text(*start)
                .and_then(|t| t.as_bytes().get(range))
                .map(|b| Stored::Ascii(AsciiSlice(b))),
            JsStringData::Latin1 { bytes, .. } => bytes.get(range).map(|slice| {
                if data.is_ascii() {
                    debug_assert!(slice.is_ascii());
                    Stored::Ascii(AsciiSlice(slice))
                } else {
                    Stored::Latin1(slice)
                }
            }),
            JsStringData::Slice { parent, start, .. } if *parent == super::BUFFER_PARENT => self
                .buffer_bytes(*start)
                .and_then(|bytes| bytes.get(range))
                .map(|slice| {
                    if data.is_ascii() {
                        debug_assert!(slice.is_ascii());
                        Stored::Ascii(AsciiSlice(slice))
                    } else {
                        Stored::Latin1(slice)
                    }
                }),
            JsStringData::Slice {
                parent, start, len, ..
            } if *parent == super::NURSERY_PARENT => self
                .nursery_bytes(*start, *len)
                .and_then(|bytes| bytes.get(range))
                .map(|slice| {
                    if data.is_ascii() {
                        debug_assert!(slice.is_ascii());
                        Stored::Ascii(AsciiSlice(slice))
                    } else {
                        Stored::Latin1(slice)
                    }
                }),
            JsStringData::Utf16 { units, .. } => units.get(range).map(Stored::Utf16),
            JsStringData::Slice { parent, start, .. } if *parent == super::WIDE_PARENT => {
                self.wide_slice_view(*start, offset, len).map(Stored::Wide)
            }
            JsStringData::Slice { .. } | JsStringData::Rope { .. } => None,
        };
        stored.ok_or_else(invalid_string_length)
    }

    /// Fast path for slicing a flat string into a slice view or inline short ASCII copy.
    /// Returns `None` for ropes, nested slices, and copies that need the general path.
    #[inline(always)]
    pub(super) fn fast_flat_slice(
        &mut self,
        parent: StringId,
        start: u32,
        len: u32,
    ) -> Option<StringId> {
        let data = self.get(parent)?;
        if matches!(data, JsStringData::Slice { .. } | JsStringData::Rope { .. }) {
            return None;
        }
        let parent_len = data.len();
        if start >= parent_len || len == 0 {
            return None;
        }
        let clamped = len.min(parent_len - start);
        if start == 0 && clamped == parent_len {
            return Some(parent);
        }
        if clamped > 1
            && let JsStringData::AsciiShort { bytes, .. } = data
            && let Some(sub) = bytes.get(start as usize..start as usize + clamped as usize)
            && let Some(short) = JsStringData::short_ascii(sub)
        {
            return Some(self.alloc_data(short));
        }
        let small = !matches!(data, JsStringData::Utf16 { .. })
            && parent_len > 64
            && (clamped < 64 || (clamped as usize) * 16 < parent_len as usize);
        if !small {
            let ascii = data.is_ascii();
            let wide = data.is_wide_flag();
            let slice = JsStringData::slice(parent, start, clamped, ascii, wide);
            return Some(self.alloc_data(slice));
        }
        if clamped > 1
            && clamped as usize <= ascii::SHORT
            && let Some(bytes) = data.ascii_bytes()
            && let Some(bytes) = bytes.get(start as usize..start as usize + clamped as usize)
            && let Some(short) = JsStringData::short_ascii(bytes)
        {
            return Some(self.alloc_data(short));
        }
        None
    }

    /// Returns flat ASCII bytes for static and `JsStringData` ASCII strings without sret.
    /// Slices, Latin-1, UTF-16, wide blocks, and ropes return `None` for the caller's fallback.
    #[inline(always)]
    pub(crate) fn ascii_bytes(&self, id: StringId) -> Option<&[u8]> {
        if !id.is_gc_managed() {
            let raw = id.0 as usize;
            return Some(if raw == 0 {
                &[]
            } else {
                &STATIC_LATIN1[raw - 1..raw]
            });
        }
        let data = self.get(id)?;
        if let JsStringData::Slice {
            parent, start, len, ..
        } = data
            && *parent == super::NURSERY_PARENT
            && data.is_ascii()
        {
            return self.nursery_bytes(*start, *len);
        }
        data.ascii_bytes()
    }

    /// Slices `start..end` of `input`, reusing static ASCII ids and `short_cache` entries.
    /// Keeps short match tokens allocated once so repeated property lookups hit `key_atom`.
    #[inline(always)]
    pub(crate) fn slice_match_cached(&mut self, input: StringId, start: u32, end: u32) -> StringId {
        let len = end.saturating_sub(start) as usize;
        if len == 0 {
            return StringId::EMPTY;
        }
        let mut buf = [0u8; super::build::SHORT_JOIN_MAX];
        let hit = if let Some(super::Text::Latin1(bytes)) = self.text(input)
            && let Some(slice) = bytes.get(start as usize..start as usize + len)
        {
            if len == 1 && slice[0] < 128 {
                return StringId(u32::from(slice[0]) + 1);
            }
            if len <= super::short_cache::MAX_LEN && self.is_ascii(input) {
                buf[..len].copy_from_slice(slice);
                true
            } else {
                false
            }
        } else {
            false
        };
        if hit {
            return self.intern_short_cached(&buf, len);
        }
        self.slice(input, start, len as u32)
    }

    /// Materializes match `[0..=N]` strings from a flat ASCII `input` in one pass.
    /// Short captures reuse static ids or `short_cache`; `<= 64`-byte inputs avoid re-lookups.
    pub(crate) fn fill_ascii_captures(
        &mut self,
        input: StringId,
        input_len: u32,
        whole: (u32, u32),
        captures: &[Option<core::ops::Range<usize>>],
        out: &mut alloc::vec::Vec<crate::value::Value>,
    ) {
        use crate::value::Value;
        let len_usize = input_len as usize;
        if len_usize <= 64
            && let Some(bytes) = self.ascii_bytes(input)
            && bytes.len() == len_usize
        {
            let mut stack = [0u8; 64];
            stack[..len_usize].copy_from_slice(bytes);
            let text = &stack[..len_usize];
            out.push(Value::from_string(
                self.slice_flat_ascii_64(input, input_len, text, whole.0, whole.1),
            ));
            for capture in captures {
                let val = match capture {
                    Some(range) => Value::from_string(self.slice_flat_ascii_64(
                        input,
                        input_len,
                        text,
                        range.start as u32,
                        range.end as u32,
                    )),
                    None => Value::UNDEFINED,
                };
                out.push(val);
            }
            return;
        }
        out.push(Value::from_string(
            self.slice_ascii_one(input, input_len, whole.0, whole.1),
        ));
        for capture in captures {
            let val = match capture {
                Some(range) => Value::from_string(self.slice_ascii_one(
                    input,
                    input_len,
                    range.start as u32,
                    range.end as u32,
                )),
                None => Value::UNDEFINED,
            };
            out.push(val);
        }
    }

    #[inline(always)]
    fn slice_flat_ascii_64(
        &mut self,
        input: StringId,
        input_len: u32,
        text: &[u8],
        start: u32,
        end: u32,
    ) -> StringId {
        let len = end.saturating_sub(start);
        if len == 0 {
            return StringId::EMPTY;
        }
        if start == 0 && len == input_len {
            return input;
        }
        let s = start as usize;
        let n = len as usize;
        if n == 1 {
            return StringId(u32::from(text[s]) + 1);
        }
        if n <= super::short_cache::MAX_LEN {
            let mut raw = [0u8; 8];
            raw[0] = n as u8;
            raw[1..1 + n].copy_from_slice(&text[s..s + n]);
            return self.intern_short_key(u64::from_le_bytes(raw));
        }
        if n <= ascii::SHORT {
            let mut buf = [0u8; ascii::SHORT];
            buf[..n].copy_from_slice(&text[s..s + n]);
            return self.alloc_short_inline(buf, n as u8);
        }
        self.alloc_ascii_slice_inline(input, start, len)
    }

    #[inline(always)]
    fn slice_ascii_one(
        &mut self,
        input: StringId,
        input_len: u32,
        start: u32,
        end: u32,
    ) -> StringId {
        let len = end.saturating_sub(start);
        if len == 0 {
            return StringId::EMPTY;
        }
        if start == 0 && len == input_len {
            return input;
        }
        self.slice(input, start, len)
    }

    /// Returns the ASCII `&str` directly for static and flat ASCII strings without flattening.
    /// Slices of ASCII, shared text and ASCII buffers run out-of-line; others return `None`.
    #[allow(dead_code)]
    #[inline(always)]
    pub(crate) fn fast_ascii_str(&self, id: StringId) -> Option<&str> {
        if !id.is_gc_managed() {
            let end = id.0 as usize;
            return Some(STATIC_TEXT.get(end.saturating_sub(1)..end).unwrap_or(""));
        }
        let data = self.get(id)?;
        match data {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                data.ascii_str()
            }
            JsStringData::Slice {
                parent, start, len, ..
            } => self.slice_ascii_str(*parent, *start, *len, data.is_ascii()),
            _ => None,
        }
    }

    #[allow(dead_code)]
    #[inline(never)]
    fn slice_ascii_str(&self, parent: StringId, start: u32, len: u32, ascii: bool) -> Option<&str> {
        if parent == StringId::EMPTY {
            return self.shared_text(start)?.get(..len as usize);
        }
        if parent == super::BUFFER_PARENT {
            if !ascii {
                return None;
            }
            let bytes = self.buffer_bytes(start)?.get(..len as usize)?;
            debug_assert!(bytes.is_ascii());
            return core::str::from_utf8(bytes).ok();
        }
        if parent == super::NURSERY_PARENT {
            if !ascii {
                return None;
            }
            let bytes = self.nursery_bytes(start, len)?.get(..len as usize)?;
            debug_assert!(bytes.is_ascii());
            return core::str::from_utf8(bytes).ok();
        }
        let end = (start as usize).checked_add(len as usize)?;
        let range = start as usize..end;
        match self.get(parent)? {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                data.ascii_str_range(range)
            }
            JsStringData::Slice {
                parent: root,
                start: slot,
                ..
            } if *root == StringId::EMPTY => self.shared_text(*slot)?.get(range),
            JsStringData::Slice {
                parent: root,
                start: slot,
                ..
            } if *root == super::BUFFER_PARENT && ascii => {
                let bytes = self.buffer_bytes(*slot)?.get(range)?;
                debug_assert!(bytes.is_ascii());
                core::str::from_utf8(bytes).ok()
            }
            JsStringData::Slice {
                parent: root,
                start: slot,
                len: nlen,
                ..
            } if *root == super::NURSERY_PARENT && ascii => {
                let bytes = self.nursery_bytes(*slot, *nlen)?.get(range)?;
                debug_assert!(bytes.is_ascii());
                core::str::from_utf8(bytes).ok()
            }
            _ => None,
        }
    }

    /// Returns verified ASCII bytes directly for static and flat ASCII strings without flattening.
    /// Slices of ASCII, shared text and ASCII buffers run out-of-line; others return `None`.
    #[inline(always)]
    pub(crate) fn fast_ascii_bytes(&self, id: StringId) -> Option<AsciiSlice<'_>> {
        if !id.is_gc_managed() {
            let raw = id.0 as usize;
            let bytes = if raw == 0 {
                &[][..]
            } else {
                &STATIC_LATIN1[raw - 1..raw]
            };
            return Some(AsciiSlice(bytes));
        }
        let data = self.get(id)?;
        match data {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                Some(AsciiSlice(data.ascii_bytes()?))
            }
            JsStringData::Latin1 { bytes, .. } if data.is_ascii() => {
                debug_assert!(bytes.is_ascii());
                Some(AsciiSlice(bytes))
            }
            JsStringData::Slice {
                parent, start, len, ..
            } => self.slice_ascii_bytes(*parent, *start, *len, data.is_ascii()),
            _ => None,
        }
    }

    #[inline(never)]
    fn slice_ascii_bytes(
        &self,
        parent: StringId,
        start: u32,
        len: u32,
        ascii: bool,
    ) -> Option<AsciiSlice<'_>> {
        if parent == StringId::EMPTY {
            return self
                .shared_text(start)?
                .as_bytes()
                .get(..len as usize)
                .map(AsciiSlice);
        }
        if parent == super::BUFFER_PARENT {
            if !ascii {
                return None;
            }
            let bytes = self.buffer_bytes(start)?.get(..len as usize)?;
            debug_assert!(bytes.is_ascii());
            return Some(AsciiSlice(bytes));
        }
        if parent == super::NURSERY_PARENT {
            if !ascii {
                return None;
            }
            let bytes = self.nursery_bytes(start, len)?.get(..len as usize)?;
            debug_assert!(bytes.is_ascii());
            return Some(AsciiSlice(bytes));
        }
        let end = (start as usize).checked_add(len as usize)?;
        let range = start as usize..end;
        match self.get(parent)? {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => data
                .ascii_bytes()
                .and_then(|bytes| bytes.get(range))
                .map(AsciiSlice),
            JsStringData::Slice {
                parent: root,
                start: slot,
                ..
            } if *root == StringId::EMPTY => self
                .shared_text(*slot)?
                .as_bytes()
                .get(range)
                .map(AsciiSlice),
            JsStringData::Slice {
                parent: root,
                start: slot,
                ..
            } if *root == super::BUFFER_PARENT && ascii => {
                let bytes = self.buffer_bytes(*slot)?.get(range)?;
                debug_assert!(bytes.is_ascii());
                Some(AsciiSlice(bytes))
            }
            JsStringData::Slice {
                parent: root,
                start: slot,
                len: nlen,
                ..
            } if *root == super::NURSERY_PARENT && ascii => {
                let bytes = self.nursery_bytes(*slot, *nlen)?.get(range)?;
                debug_assert!(bytes.is_ascii());
                Some(AsciiSlice(bytes))
            }
            JsStringData::Latin1 { bytes, .. } if ascii => {
                let bytes = bytes.get(range)?;
                debug_assert!(bytes.is_ascii());
                Some(AsciiSlice(bytes))
            }
            _ => None,
        }
    }

    /// Borrows a flat view directly when `id` needs neither flattening nor widening.
    /// Shared by `StringArena::with_view` and `Heap::with_string_view` to avoid extra lookups.
    #[inline(always)]
    pub(crate) fn fast_view(&self, id: StringId, wide: bool) -> Option<TextView<'_>> {
        if !id.is_gc_managed() && !wide {
            let raw = id.0 as usize;
            let bytes = if raw == 0 {
                &[][..]
            } else {
                &STATIC_LATIN1[raw - 1..raw]
            };
            return Some(TextView::Ascii(AsciiSlice(bytes)));
        }
        let data = self.get(id)?;
        match data {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) if !wide => {
                data.ascii_bytes()
                    .map(|bytes| TextView::Ascii(AsciiSlice(bytes)))
            }
            JsStringData::Latin1 { bytes, .. } if !wide && data.is_ascii() => {
                Some(TextView::Ascii(AsciiSlice(bytes)))
            }
            JsStringData::Utf16 { units, .. } => Some(TextView::Wide(units)),
            _ => None,
        }
    }

    /// Lends `id` to a matcher, as UTF-16 if `wide` is set. Only Latin-1 text outside ASCII has
    /// to be converted without that, because UTF-8 and UTF-16 both store it differently.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn with_view<T>(
        &mut self,
        id: StringId,
        wide: bool,
        read: impl FnOnce(TextView<'_>) -> T,
    ) -> T {
        if let Some(view) = self.fast_view(id, wide) {
            return read(view);
        }
        let mut read = Some(read);
        self.with_view_slow(id, wide, &mut |view| {
            read.take().expect("with_view_slow calls once")(view)
        })
    }

    #[inline(always)]
    pub(crate) fn with_view_slow<T>(
        &mut self,
        id: StringId,
        wide: bool,
        read: &mut dyn FnMut(TextView<'_>) -> T,
    ) -> T {
        let mut slot = None;
        if self
            .try_with_view_slow_dyn(id, wide, &mut |view| slot = Some(read(view)))
            .is_err()
        {
            slot = Some(read(TextView::Ascii(AsciiSlice(&[]))));
        }
        slot.expect("with_view_slow calls once")
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn try_with_view_slow_dyn(
        &mut self,
        id: StringId,
        wide: bool,
        read: &mut dyn FnMut(TextView<'_>),
    ) -> Result<(), JsError> {
        let widened = self.view.id == id;
        let bytes = match self.try_stored(id)? {
            Stored::Ascii(text) if !wide => {
                read(TextView::Ascii(text));
                return Ok(());
            }
            Stored::Utf16(units) => {
                read(TextView::Wide(units));
                return Ok(());
            }
            Stored::Wide(slice) => {
                let len = slice.len();
                if len < CACHED_LENGTH {
                    let mut units = [0u16; CACHED_LENGTH];
                    for (slot, unit) in units.iter_mut().zip(slice.iter()) {
                        *slot = unit;
                    }
                    read(TextView::Wide(&units[..len]));
                    return Ok(());
                }
                if !widened {
                    let units = slice.to_vec().into_boxed_slice();
                    self.view = ViewCache { id, units };
                }
                read(TextView::Wide(&self.view.units));
                return Ok(());
            }
            Stored::Ascii(text) => text.as_bytes(),
            Stored::Latin1(bytes) => bytes,
        };
        if bytes.len() < CACHED_LENGTH {
            let mut units = [0u16; CACHED_LENGTH];
            for (unit, &byte) in units.iter_mut().zip(bytes) {
                *unit = u16::from(byte);
            }
            read(TextView::Wide(&units[..bytes.len()]));
            return Ok(());
        }
        if !widened {
            let units = bytes.iter().map(|&byte| u16::from(byte)).collect();
            self.view = ViewCache { id, units };
        }
        read(TextView::Wide(&self.view.units));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, vec};
    use alloc::borrow::ToOwned;
    use crate::string::Text;

    fn latin1(arena: &mut StringArena, id: StringId) -> Option<&[u8]> {
        match arena.read(id) {
            Text::Latin1(bytes) => Some(bytes),
            Text::Utf16(_) | Text::Wide(_) => None,
        }
    }

    fn text(arena: &mut StringArena, id: StringId, wide: bool) -> (bool, Vec<u16>) {
        arena.with_view(id, wide, |view| match view {
            TextView::Ascii(ascii) => (
                true,
                ascii.as_bytes().iter().map(|&b| u16::from(b)).collect(),
            ),
            TextView::Wide(units) => (false, units.to_vec()),
        })
    }

    fn address(arena: &mut StringArena, id: StringId) -> usize {
        arena.with_view(id, false, |view| match view {
            TextView::Ascii(ascii) => ascii.as_bytes().as_ptr() as usize,
            TextView::Wide(units) => units.as_ptr() as usize,
        })
    }

    #[test]
    fn views_agree_with_code_units_on_every_repeat() {
        let mut arena = StringArena::new();
        let ascii = "ab".repeat(CACHED_LENGTH);
        for source in ["", "a", "\0", "abc", "caf\u{e9}", "\u{3b1}b", &ascii] {
            for source in [source.to_owned(), format!("{ascii}\u{e9}{source}")] {
                let whole = arena.intern_str(&source);
                let len = arena.len(whole);
                let tail = arena.slice_view(whole, 1, len);
                let rope = arena.rope(tail, whole);
                for id in [whole, tail, rope, whole] {
                    let expected = arena.code_units(id);
                    let is_plain = expected.iter().all(|&unit| unit < 0x80);
                    for wide in [false, false, false, true, true, false] {
                        let (is_ascii, units) = text(&mut arena, id, wide);
                        assert_eq!(units, expected);
                        assert!(!is_ascii || (is_plain && !wide));
                    }
                }
            }
        }
    }

    #[test]
    fn ascii_and_utf16_text_is_lent_from_where_it_is_stored() {
        let mut arena = StringArena::new();
        let ascii = arena.intern_latin1(&[b'x'; 1000]);
        let wide = arena.intern_utf16(&[0x3b1; 1000]);
        for (whole, unit_size) in [(ascii, 1), (wide, 2)] {
            let slice = arena.slice_view(whole, 300, 500);
            let inner = arena.slice_view(slice, 100, 200);
            let start = address(&mut arena, whole);
            let bytes = arena.live_bytes();
            for (id, offset) in [(whole, 0), (slice, 300), (inner, 400)] {
                assert_eq!(address(&mut arena, id), start + offset * unit_size);
            }
            assert_eq!(arena.live_bytes(), bytes);
            assert!(arena.view.units.is_empty());
        }
    }

    #[test]
    fn matches_start_at_the_front_of_a_surrogate_pair() {
        let view = TextView::Wide(&[0xd83d, 0xde00, 0xde00, 0x61, 0xd83d]);
        let starts = [0, 1, 2, 3, 4, 5].map(|index| view.character_start(index));
        assert_eq!(starts, [0, 0, 2, 3, 4, 5]);
    }

    #[test]
    fn a_long_text_is_widened_once() {
        let mut arena = StringArena::new();
        let long = arena.intern_latin1(&[0xe9; CACHED_LENGTH]);
        let first = address(&mut arena, long);
        let short = arena.intern_latin1(b"caf\xe9");
        assert_eq!(text(&mut arena, short, false).1, [0x63, 0x61, 0x66, 0xe9]);
        let ascii = arena.intern_latin1(&[b'x'; CACHED_LENGTH]);
        assert!(text(&mut arena, ascii, false).0);
        assert!(arena.view.id == long);
        assert_eq!(address(&mut arena, long), first);
    }

    #[test]
    fn a_freed_id_drops_its_view() {
        let mut arena = StringArena::new();
        let first = arena.intern_latin1(&[0xe9; CACHED_LENGTH]);
        text(&mut arena, first, false);
        assert!(!arena.view.units.is_empty());
        arena.sweep(true, drop);
        assert!(arena.view.units.is_empty());
        let second = arena.intern_latin1(&[0xe8; CACHED_LENGTH]);
        assert_eq!(first, second);
        assert_eq!(text(&mut arena, second, false).1, [0xe8; CACHED_LENGTH]);
    }

    #[test]
    fn clear_large_view_drops_only_views_at_or_above_threshold() {
        let mut arena = StringArena::new();
        let medium_bytes = vec![0xe9; LARGE_VIEW_UNITS / 2];
        let medium = arena.intern_latin1(&medium_bytes);
        let medium_addr = address(&mut arena, medium);
        arena.clear_large_view();
        assert!(!arena.view_is_empty());
        assert_eq!(address(&mut arena, medium), medium_addr);

        let large_bytes = vec![0xe9; LARGE_VIEW_UNITS];
        let large_latin1 = arena.intern_latin1(&large_bytes);
        let len = arena.with_view(large_latin1, false, |view| match view {
            TextView::Wide(units) => units.len(),
            TextView::Ascii(_) => 0,
        });
        assert_eq!(len, LARGE_VIEW_UNITS);
        assert!(!arena.view_is_empty());
        arena.clear_large_view();
        assert!(arena.view_is_empty());
        let rebuilt = arena.with_view(large_latin1, false, |view| match view {
            TextView::Wide(units) => (units.len(), units[0], units[LARGE_VIEW_UNITS - 1]),
            TextView::Ascii(_) => (0, 0, 0),
        });
        assert_eq!(rebuilt, (LARGE_VIEW_UNITS, 0x00e9, 0x00e9));

        let wide_src = "a".repeat(LARGE_VIEW_UNITS - 1) + "\u{20AC}";
        let large_wide = arena.intern_str(&wide_src);
        let tail = arena.with_view(large_wide, false, |view| match view {
            TextView::Wide(units) => (units.len(), units[LARGE_VIEW_UNITS - 1]),
            TextView::Ascii(_) => (0, 0),
        });
        assert_eq!(tail, (LARGE_VIEW_UNITS, 0x20AC));
        assert!(!arena.view_is_empty());
        arena.clear_large_view();
        assert!(arena.view_is_empty());
        let rebuilt_wide = arena.with_view(large_wide, false, |view| match view {
            TextView::Wide(units) => (units.len(), units[0], units[LARGE_VIEW_UNITS - 1]),
            TextView::Ascii(_) => (0, 0, 0),
        });
        assert_eq!(rebuilt_wide, (LARGE_VIEW_UNITS, u16::from(b'a'), 0x20AC));
    }

    #[test]
    fn adopted_text_equals_interned_text() {
        let mut arena = StringArena::new();
        for bytes in [&b""[..], b"a", b"\xe9", b"abc", b"caf\xe9", b"\xc3\xa9"] {
            let interned = arena.intern_latin1(bytes);
            let before = arena.live_bytes();
            let adopted = arena.adopt_latin1(bytes.to_vec());
            assert_eq!(arena.code_units(adopted), arena.code_units(interned));
            assert_eq!(arena.is_ascii(adopted), arena.is_ascii(interned));
            assert_eq!(latin1(&mut arena, adopted), Some(bytes));
            let added = if adopted.is_gc_managed() {
                bytes.len()
            } else {
                0
            };
            assert_eq!(arena.live_bytes(), before + added);
        }
    }

    #[test]
    fn slices_flatten_from_their_own_range() {
        let mut arena = StringArena::new();
        let latin = arena.intern_latin1(b"xxcaf\xe9yy");
        let cut = arena.slice(latin, 2, 4);
        assert_eq!(latin1(&mut arena, cut), Some(&b"caf\xe9"[..]));
        assert_eq!(arena.code_units(cut), [0x63, 0x61, 0x66, 0xe9]);
        assert_eq!(arena.as_latin1(cut), Some(&b"caf\xe9"[..]));
        let wide = arena.intern_utf16(&[0x3b1, 0x61, 0x62, 0x3b2]);
        let narrow = arena.slice(wide, 1, 2);
        assert_eq!(latin1(&mut arena, narrow), None);
        assert_eq!(arena.code_units(narrow), [0x61, 0x62]);
        assert_eq!(arena.as_latin1(narrow), Some(&b"ab"[..]));
    }

    #[test]
    fn stored_keeps_ascii_latin1_and_buffer_without_widening() {
        let mut arena = StringArena::new();
        let chunk = arena.adopt_latin1_chunk(vec![b'a'; CACHED_LENGTH], true);
        assert_eq!(
            text(&mut arena, chunk, false),
            (true, vec![u16::from(b'a'); CACHED_LENGTH])
        );
        assert!(arena.view.units.is_empty());

        let mut buf = arena.intern_str("0123456789ab");
        for _ in 0..120 {
            buf = arena
                .concat(buf, StringId(1 + u32::from(b'x')))
                .expect("append");
        }
        assert_eq!(arena.len(buf), 132);
        assert!(!arena.buffers.is_empty());
        assert!(text(&mut arena, buf, false).0);
        assert!(arena.view.units.is_empty());

        let latin = arena.intern_latin1(&[0xE9]);
        let non_ascii = arena.concat(buf, latin).expect("non-ascii append");
        let (ascii, units) = text(&mut arena, non_ascii, false);
        assert!(!ascii);
        assert_eq!(units.last(), Some(&0xE9));
        let units = text(&mut arena, buf, false).1;
        assert_eq!(units.len(), 132);
        assert_eq!(units.last(), Some(&u16::from(b'x')));

        let encoded = arena.intern_latin1(b"\xc3\xa9");
        assert!(!arena.is_ascii(encoded));
        assert_eq!(text(&mut arena, encoded, false), (false, vec![0xC3, 0xA9]));
    }
}
