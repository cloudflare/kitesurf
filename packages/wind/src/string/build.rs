// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! New text put together from pieces. Every piece goes straight into its place, because most
//! results are so short that one temporary string costs more than all the copying.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use smallvec::{SmallVec, smallvec};

use super::ascii::{JsStringData, SHORT};
use super::text::Text;
use super::{Pending, Piece, StringArena, invalid_string_length};
use crate::error::JsError;
use crate::value::{StringId, Value};

/// Longest result that `+` copies. Such short text is nearly always read, as a property name or in
/// a comparison. Copying longer text costs a `malloc`, for results that are often only joined on.
const SHORT_CONCAT: u32 = 12;

/// Longest template result that is copied. A template joins several pieces at once, so it can
/// copy more than `+` before one rope for each piece would be cheaper.
const SHORT_TEMPLATE: usize = 256;

/// Up to here, one byte after the other is faster than a bulk copy.
const FEW: usize = 8;

/// Longest template that is joined in one stack buffer before its single allocation.
const TEMPLATE_INLINE: usize = 64;

const _: () = assert!(super::STATIC_LAST_ID as usize == super::STATIC_LATIN1.len());
const _: () = assert!(super::STATIC_STRING_COUNT == super::STATIC_LAST_ID + 1);
const _: () = assert!(super::STATIC_LAST_ID <= u8::MAX as u32);

#[path = "chunks.rs"]
mod chunks;
#[path = "tail.rs"]
mod tail;
use tail::TAIL_APPEND_MAX;

/// Chunk size for long Latin-1 builds; a power of two so `SmallVec` hits it without slack.
/// Completed chunks become balanced rope leaves, avoiding doubling copies and multi-MiB holes.
const CHUNK_BYTES: usize = 512 * 1024;

const STAGING: usize = 64;
const FAILED_SENTINEL: u8 = u8::MAX - 1;
const UTF16_SENTINEL: u8 = u8::MAX;

enum Units {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
    Failed(usize),
}
/// Text in JS code units, staging short writes inline before flushing 64-byte blocks.
/// Nothing goes through UTF-8, so lone surrogates survive.
pub(crate) struct TextBuilder {
    buf: [u8; STAGING],
    buf_len: u8,
    ascii: bool,
    units: Units,
    chunks: Option<Box<chunks::Latin1Chunks>>,
}

impl Default for TextBuilder {
    fn default() -> Self {
        Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(Vec::new()),
            chunks: None,
        }
    }
}

impl TextBuilder {
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        let out = if bytes <= STAGING {
            Vec::new()
        } else {
            Vec::with_capacity(bytes)
        };
        Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(out),
            chunks: None,
        }
    }
    /// Creates a Latin-1 builder with fallible preallocation capped at `CHUNK_BYTES`.
    pub(crate) fn try_with_capacity(bytes: usize) -> Result<Self, JsError> {
        if bytes > super::MAX_STRING_UNITS as usize {
            return Err(invalid_string_length());
        }
        let out = if bytes > STAGING {
            Vec::with_capacity(bytes.min(CHUNK_BYTES))
        } else {
            Vec::new()
        };
        Ok(Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(out),
            chunks: None,
        })
    }

    #[inline(always)]
    pub(crate) fn is_failed(&self) -> bool {
        self.buf_len == FAILED_SENTINEL
    }

    #[cold]
    #[inline(never)]
    fn mark_failed(&mut self) {
        let len = self.len();
        self.buf_len = FAILED_SENTINEL;
        self.chunks = None;
        self.units = Units::Failed(len);
    }

    #[inline(always)]
    fn check_ok(&mut self) -> Result<(), JsError> {
        if !self.is_failed() && self.len() <= super::MAX_STRING_UNITS as usize {
            return Ok(());
        }
        self.mark_failed();
        Err(invalid_string_length())
    }

    #[inline(always)]
    fn exceeds_limit(&self, more: usize) -> bool {
        if self.is_failed() {
            return true;
        }
        match self.len().checked_add(more) {
            Some(total) => total > super::MAX_STRING_UNITS as usize,
            None => true,
        }
    }

    #[inline(always)]
    fn check_total(&self, more: usize) -> Result<usize, JsError> {
        if self.exceeds_limit(more) {
            return Err(invalid_string_length());
        }
        Ok(self.len() + more)
    }

    pub(crate) fn from_pooled(bytes: Vec<u8>) -> Self {
        debug_assert!(bytes.is_empty());
        Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(bytes),
            chunks: None,
        }
    }

    pub(crate) fn try_reserve(&mut self, more: usize) -> bool {
        if self.is_failed() || self.len().saturating_add(more) > super::MAX_STRING_UNITS as usize {
            return false;
        }
        match &mut self.units {
            Units::Latin1(bytes) => {
                let cur = bytes.len() + usize::from(self.buf_len);
                let limit = bytes.capacity().max(CHUNK_BYTES);
                let needed = cur.saturating_add(more).min(limit);
                if needed <= STAGING || needed <= bytes.capacity() {
                    return true;
                }
                let target = needed
                    .max(bytes.capacity().saturating_mul(2))
                    .clamp(256, limit);
                bytes.try_reserve(target - bytes.len()).is_ok()
            }
            Units::Utf16(units) => {
                let needed = units.len().saturating_add(more);
                if needed <= units.capacity() {
                    return true;
                }
                let target = needed.max(units.capacity().saturating_mul(2)).max(256);
                units.try_reserve(target - units.len()).is_ok()
            }
            Units::Failed(_) => false,
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.units {
            Units::Latin1(bytes) => {
                self.chunks.as_ref().map_or(0, |c| c.prefix)
                    + bytes.len()
                    + usize::from(self.buf_len)
            }
            Units::Utf16(units) => units.len(),
            Units::Failed(len) => *len,
        }
    }

    pub(crate) fn as_text(&mut self) -> Text<'_> {
        if let Units::Latin1(out) = &mut self.units {
            let tail = usize::from(self.buf_len);
            if self.chunks.is_none() && out.is_empty() {
                return Text::Latin1(&self.buf[..tail]);
            }
            if tail > 0 {
                chunks::push_latin1_grow(&mut self.chunks, out, &self.buf[..tail]);
                self.buf_len = 0;
            }
            if let Some(state) = self.chunks.take() {
                chunks::flatten_latin1(state, out);
            }
        }
        match &self.units {
            Units::Latin1(bytes) => Text::Latin1(bytes),
            Units::Utf16(units) => Text::Utf16(units),
            Units::Failed(_) => Text::Latin1(&[]),
        }
    }

    pub(crate) fn push_text(&mut self, text: Text<'_>) {
        match text {
            Text::Latin1(&[byte]) => self.push_byte(byte),
            Text::Latin1(bytes) => self.push_latin1(bytes),
            Text::Utf16(_) | Text::Wide(_) => {
                if self.buf_len < FAILED_SENTINEL {
                    self.widen_to_utf16(text.len());
                }
                if self.exceeds_limit(text.len()) {
                    self.mark_failed();
                    return;
                }
                let Units::Utf16(out) = &mut self.units else {
                    return;
                };
                match text {
                    Text::Utf16(units) => out.extend_from_slice(units),
                    Text::Wide(wide) => wide.append_to(out),
                    Text::Latin1(_) => {}
                }
            }
        }
    }

    /// Fallibly appends `text`, enforcing `MAX_STRING_UNITS` and widening-safe reservation.
    #[inline(always)]
    pub(crate) fn try_push_text(&mut self, text: Text<'_>) -> Result<(), JsError> {
        self.push_text(text);
        self.check_ok()
    }

    #[cold]
    #[inline(never)]
    fn widen_to_utf16(&mut self, extra: usize) {
        if self.is_failed() || self.buf_len == UTF16_SENTINEL {
            return;
        }
        if self.exceeds_limit(extra) {
            self.mark_failed();
            return;
        }
        let tail = usize::from(self.buf_len);
        let prev = core::mem::replace(&mut self.units, Units::Latin1(Vec::new()));
        let Units::Latin1(bytes) = prev else {
            self.units = prev;
            return;
        };
        let mut wide = if let Some(state) = self.chunks.take() {
            chunks::widen_latin1_chunks(state, bytes, tail + extra)
        } else {
            let mut wide = Vec::with_capacity(bytes.capacity().max(bytes.len() + tail + extra));
            wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            wide
        };
        wide.extend(self.buf[..tail].iter().map(|&byte| u16::from(byte)));
        self.buf_len = UTF16_SENTINEL;
        self.units = Units::Utf16(wide);
    }

    #[inline(always)]
    pub(crate) fn try_push_byte(&mut self, byte: u8) -> Result<(), JsError> {
        self.push_byte(byte);
        self.check_ok()
    }

    #[inline(always)]
    pub(crate) fn push_byte(&mut self, byte: u8) {
        if byte >= 0x80 {
            self.ascii = false;
        }
        let pos = usize::from(self.buf_len);
        if pos < STAGING {
            self.buf[pos] = byte;
            self.buf_len = (pos + 1) as u8;
            return;
        }
        self.push_byte_flush(byte);
    }

    #[inline(never)]
    fn push_byte_flush(&mut self, byte: u8) {
        if self.is_failed() {
            return;
        }
        if self.exceeds_limit(1) {
            self.mark_failed();
            return;
        }
        match &mut self.units {
            Units::Latin1(out) => {
                chunks::flush_block_64(&mut self.chunks, out, &self.buf);
                self.buf[0] = byte;
                self.buf_len = 1;
            }
            Units::Utf16(out) => out.push(u16::from(byte)),
            Units::Failed(_) => {}
        }
    }

    #[inline(always)]
    pub(crate) fn push_latin1(&mut self, bytes: &[u8]) {
        let start = usize::from(self.buf_len);
        let end = start.saturating_add(bytes.len());
        if end <= STAGING {
            if bytes.len() <= FEW {
                if !chunks::copy_up_to_8(&mut self.buf[start..end], bytes) {
                    self.ascii = false;
                }
            } else if !chunks::copy_slice_no_bulk(&mut self.buf[start..end], bytes) {
                self.ascii = false;
            }
            self.buf_len = end as u8;
            return;
        }
        self.push_latin1_flush(bytes);
    }

    #[inline(never)]
    fn push_latin1_flush(&mut self, bytes: &[u8]) {
        if self.is_failed() {
            return;
        }
        if self.exceeds_limit(bytes.len()) {
            self.mark_failed();
            return;
        }
        self.flush_latin1_body::<true>(bytes);
    }

    #[inline(always)]
    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        let start = usize::from(self.buf_len);
        let end = start.saturating_add(bytes.len());
        if end <= STAGING {
            if bytes.len() <= FEW {
                chunks::copy_up_to_8(&mut self.buf[start..end], bytes);
            } else {
                chunks::copy_slice_no_bulk(&mut self.buf[start..end], bytes);
            }
            self.buf_len = end as u8;
            return;
        }
        self.push_ascii_flush(bytes);
    }

    #[inline(never)]
    fn push_ascii_flush(&mut self, bytes: &[u8]) {
        if self.is_failed() {
            return;
        }
        if self.exceeds_limit(bytes.len()) {
            self.mark_failed();
            return;
        }
        self.flush_latin1_body::<false>(bytes);
    }

    fn flush_latin1_body<const CHECK_ASCII: bool>(&mut self, bytes: &[u8]) {
        let Units::Latin1(out) = &mut self.units else {
            if let Units::Utf16(out) = &mut self.units {
                out.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            return;
        };
        let start = usize::from(self.buf_len);
        if !CHECK_ASCII && start == 0 && bytes.len() > 256 {
            chunks::push_latin1_grow(&mut self.chunks, out, bytes);
            return;
        }
        let room = STAGING - start;
        let block_ascii = chunks::copy_slice_no_bulk(&mut self.buf[start..STAGING], &bytes[..room]);
        chunks::flush_block_64(&mut self.chunks, out, &self.buf);
        if CHECK_ASCII && !block_ascii {
            self.ascii = false;
        }
        self.buf_len = 0;
        let mut rest = &bytes[room..];
        if rest.len() > 256 {
            chunks::push_latin1_grow(&mut self.chunks, out, rest);
            if CHECK_ASCII && self.ascii && !rest.is_ascii() {
                self.ascii = false;
            }
            return;
        }
        while let Some((chunk, tail)) = rest.split_first_chunk::<STAGING>() {
            chunks::flush_block_64(&mut self.chunks, out, chunk);
            if CHECK_ASCII && !chunks::is_ascii_64(chunk) {
                self.ascii = false;
            }
            rest = tail;
        }
        if !chunks::copy_slice_no_bulk(&mut self.buf[..rest.len()], rest) && CHECK_ASCII {
            self.ascii = false;
        }
        self.buf_len = rest.len() as u8;
    }

    /// Copies `[start..self.len())` onto the end of the builder without exponential rope walks.
    fn try_repeat_from(&mut self, start: usize) -> Result<(), JsError> {
        let end = self.len();
        let count = end.saturating_sub(start);
        if count == 0 {
            return Ok(());
        }
        self.check_total(count)?;
        if let Units::Utf16(out) = &mut self.units {
            out.extend_from_within(start..end);
            return Ok(());
        }
        let tail = usize::from(self.buf_len);
        if let Units::Latin1(out) = &mut self.units {
            if self.chunks.is_none() && out.is_empty() && end + count <= STAGING {
                self.buf.copy_within(start..end, end);
                self.buf_len = (end + count) as u8;
                return Ok(());
            }
            if tail > 0 {
                chunks::push_latin1_grow(&mut self.chunks, out, &self.buf[..tail]);
                self.buf_len = 0;
            }
            if self.chunks.is_none() && end + count <= CHUNK_BYTES {
                out.extend_from_within(start..end);
                return Ok(());
            }
        }
        let mut cursor = start;
        let mut scratch = [0u8; 4096];
        while cursor < end {
            let take = (end - cursor).min(scratch.len());
            self.copy_latin1_window(cursor, &mut scratch[..take]);
            let Units::Latin1(out) = &mut self.units else {
                unreachable!();
            };
            chunks::push_latin1_grow(&mut self.chunks, out, &scratch[..take]);
            cursor += take;
        }
        Ok(())
    }

    fn copy_latin1_window(&self, mut pos: usize, dst: &mut [u8]) {
        let Units::Latin1(cur) = &self.units else {
            return;
        };
        let mut written = 0usize;
        if let Some(state) = self.chunks.as_deref() {
            let mut base = 0usize;
            for chunk in &state.chunks {
                let next = base + chunk.len();
                if pos < next {
                    let off = pos - base;
                    let take = (chunk.len() - off).min(dst.len() - written);
                    dst[written..written + take].copy_from_slice(&chunk[off..off + take]);
                    written += take;
                    pos += take;
                    if written == dst.len() {
                        return;
                    }
                }
                base = next;
            }
        }
        let prefix = self.chunks.as_deref().map_or(0, |s| s.prefix);
        if written < dst.len() && pos >= prefix {
            let off = pos - prefix;
            let take = cur.len().saturating_sub(off).min(dst.len() - written);
            dst[written..written + take].copy_from_slice(&cur[off..off + take]);
        }
    }

    fn push_rope(&mut self, strings: &StringArena, id: StringId) -> Result<(), JsError> {
        self.check_total(strings.len(id) as usize)?;
        let mut pending: SmallVec<[Piece; 32]> = smallvec![Piece::Text(id)];
        while let Some(piece) = pending.pop() {
            let current = match piece {
                Piece::Text(current) => current,
                Piece::Repeat(start) => {
                    self.try_repeat_from(start)?;
                    continue;
                }
            };
            match strings.pending_of(current) {
                Pending::Rope(left, right) if left == right => {
                    pending.push(Piece::Repeat(self.len()));
                    pending.push(Piece::Text(left));
                }
                Pending::Rope(left, right) => {
                    pending.push(Piece::Text(right));
                    pending.push(Piece::Text(left));
                }
                Pending::Slice => {
                    for chunk in strings.chunk_iter(current, 0, strings.len(current)) {
                        self.try_push_text(chunk)?;
                    }
                }
                Pending::None => {
                    if let Some(text) = strings.text(current) {
                        self.try_push_text(text)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Fallibly appends `id`, deduplicating doubled rope halves via `Piece::Repeat`.
    pub(crate) fn try_push_string(
        &mut self,
        strings: &StringArena,
        id: StringId,
    ) -> Result<(), JsError> {
        self.push_string(strings, id);
        self.check_ok()
    }

    #[cold]
    #[inline(never)]
    fn push_rope_or_fail(&mut self, strings: &StringArena, id: StringId) {
        if self.push_rope(strings, id).is_err() {
            self.mark_failed();
        }
    }

    pub(crate) fn push_string(&mut self, strings: &StringArena, id: StringId) {
        if let Some(data) = strings.get(id)
            && let Some(bytes) = data.ascii_bytes()
        {
            return self.push_ascii(bytes);
        }
        if let Some(text) = strings.text(id) {
            return self.push_text(text);
        }
        self.push_rope_or_fail(strings, id);
    }
    pub(crate) fn push_range(&mut self, strings: &StringArena, id: StringId, from: u32, len: u32) {
        match strings.text(id) {
            Some(text) => self.push_text(text.part(from, len)),
            None => {
                for chunk in strings.chunk_iter(id, from, from.saturating_add(len)) {
                    if self.is_failed() {
                        return;
                    }
                    self.push_text(chunk);
                }
            }
        }
    }

    /// Fallibly appends the result of `ToString` when primitive, enforcing `MAX_STRING_UNITS`.
    pub(crate) fn try_push_primitive(
        &mut self,
        strings: &StringArena,
        value: Value,
    ) -> Result<bool, JsError> {
        if !self.push_primitive(strings, value) {
            return Ok(false);
        }
        self.check_ok()?;
        Ok(true)
    }

    /// Appends the result of `ToString` when that neither runs code of the page nor throws.
    /// Holes, objects, symbols and BigInts return false and write nothing.
    pub(crate) fn push_primitive(&mut self, strings: &StringArena, value: Value) -> bool {
        if let Some(id) = value.as_string() {
            self.push_string(strings, id);
            return true;
        }
        chunks::with_primitive_text(value, |text| self.push_ascii(text)).is_some()
    }
    pub(crate) fn truncate(&mut self, len: usize) {
        match &mut self.units {
            Units::Latin1(bytes) => {
                let prefix = self.chunks.as_ref().map_or(0, |c| c.prefix) + bytes.len();
                if len >= prefix {
                    let keep = (len - prefix).min(usize::from(self.buf_len));
                    self.buf_len = keep as u8;
                    return;
                }
                self.buf_len = 0;
                if self.chunks.is_some() {
                    chunks::truncate_chunks(&mut self.chunks, bytes, len);
                } else {
                    bytes.truncate(len);
                }
            }
            Units::Utf16(units) => units.truncate(len),
            Units::Failed(_) => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn finish_unpooled_if_ok(self, strings: &mut StringArena) -> Option<(StringId, Vec<u8>)> {
        self.try_finish(strings).ok().map(|id| (id, Vec::new()))
    }

    /// Copies the short Latin-1 result into the arena and returns the pooled buffer, or
    /// `None` if the arena string limit was exceeded so shortcuts skip `JsError` construction.
    #[optimize(size)]
    pub(crate) fn finish_pooled_if_ok(
        mut self,
        strings: &mut StringArena,
    ) -> Option<(StringId, Vec<u8>)> {
        if self.is_failed() || self.len() > strings.max_string_units() as usize {
            return None;
        }
        if self.chunks.is_some() || !matches!(self.units, Units::Latin1(_)) {
            return self.finish_unpooled_if_ok(strings);
        }
        let Units::Latin1(mut out) = core::mem::replace(&mut self.units, Units::Latin1(Vec::new()))
        else {
            unreachable!();
        };
        let tail = usize::from(self.buf_len);
        if tail > 0 {
            out.extend_from_slice(&self.buf[..tail]);
        }
        if out.len() > 4096 {
            self.units = Units::Latin1(out);
            self.buf_len = 0;
            return self.finish_unpooled_if_ok(strings);
        }
        let id = if self.ascii {
            strings.intern_known_ascii(&out)
        } else {
            strings.intern_latin1(&out)
        };
        out.clear();
        Some((id, out))
    }

    /// Like `try_finish`, but copies the result into the arena and returns the emptied
    /// buffer, reporting `RangeError` when the arena string limit is exceeded.
    #[inline]
    pub(crate) fn try_finish_pooled(
        self,
        strings: &mut StringArena,
    ) -> Result<(StringId, Vec<u8>), JsError> {
        self.finish_pooled_if_ok(strings)
            .ok_or_else(invalid_string_length)
    }

    /// Fallibly finalizes the builder, enforcing `MAX_STRING_UNITS` and fallible tail flushes.
    pub(crate) fn try_finish(mut self, strings: &mut StringArena) -> Result<StringId, JsError> {
        if self.is_failed() || self.len() > strings.max_string_units() as usize {
            return Err(invalid_string_length());
        }
        let mut out = match self.units {
            Units::Latin1(out) => out,
            Units::Utf16(units) => return strings.try_adopt_utf16(units),
            Units::Failed(_) => return Err(invalid_string_length()),
        };
        let tail = usize::from(self.buf_len);
        if self.chunks.is_none() && out.is_empty() {
            let slice = &self.buf[..tail];
            return Ok(if self.ascii {
                strings.intern_ascii(slice)
            } else {
                strings.intern_latin1(slice)
            });
        }
        if tail > 0 {
            let slice = &self.buf[..tail];
            if out.len() + tail <= out.capacity() {
                out.extend_from_slice(slice);
            } else {
                chunks::push_latin1_grow(&mut self.chunks, &mut out, slice);
            }
        }
        if let Some(state) = self.chunks {
            return Ok(chunks::finish_latin1_chunks(
                strings, state, out, self.ascii,
            ));
        }
        if !self.ascii {
            return Ok(strings.adopt_latin1(out));
        }
        Ok(if out.len() <= SHORT {
            strings.intern_ascii(&out)
        } else {
            strings.adopt_ascii(out)
        })
    }

    pub(crate) fn finish(self, strings: &mut StringArena) -> StringId {
        self.try_finish(strings).unwrap_or(StringId::EMPTY)
    }
}

pub(crate) use chunks::{copy_slice_no_bulk, copy_up_to_8};
pub(super) use chunks::latin1_kind;

fn push_tiny_join_part(
    strings: &StringArena,
    out: &mut [u8; SHORT],
    len: &mut usize,
    value: Value,
) -> bool {
    if let Some(id) = value.as_string() {
        if !id.is_gc_managed() {
            if id.0 == 0 {
                return true;
            }
            if *len >= SHORT {
                return false;
            }
            out[*len] = (id.0 - 1) as u8;
            *len += 1;
            return true;
        }
        let Some(text) = strings.get(id).and_then(JsStringData::ascii_bytes) else {
            return false;
        };
        return chunks::push_tiny_bytes(out, len, text);
    }
    if let Some(int) = value.as_i32() {
        return chunks::push_tiny_i32(out, len, int);
    }
    if let Some(flag) = value.as_bool() {
        return chunks::push_tiny_bytes(out, len, if flag { b"true" } else { b"false" });
    }
    false
}

fn fill_short_values(
    strings: &StringArena,
    items: &[Value],
    sep: &[u8],
    bytes: &mut [u8; SHORT],
    len: &mut usize,
) -> bool {
    for (index, &value) in items.iter().enumerate() {
        if index > 0 && !chunks::push_tiny_bytes(bytes, len, sep) {
            return false;
        }
        if !value.is_nullish() && !push_tiny_join_part(strings, bytes, len, value) {
            return false;
        }
    }
    true
}

#[inline(always)]
fn push_tiny_non_string_join(out: &mut [u8; SHORT], len: &mut usize, value: Value) -> bool {
    if let Some(int) = value.as_i32() {
        return chunks::push_tiny_i32(out, len, int);
    }
    if let Some(flag) = value.as_bool() {
        return chunks::push_tiny_bytes(out, len, if flag { b"true" } else { b"false" });
    }
    false
}

#[inline(always)]
fn fill_short_values_byte_sep(
    strings: &StringArena,
    items: &[Value],
    sep: u8,
    bytes: &mut [u8; SHORT],
) -> Option<usize> {
    let mut len = 0usize;
    for (index, &value) in items.iter().enumerate() {
        if index > 0 {
            *bytes.get_mut(len)? = sep;
            len += 1;
        }
        if let Some(id) = value.as_string() {
            if !id.is_gc_managed() && id.0 != 0 {
                *bytes.get_mut(len)? = (id.0 - 1) as u8;
                len += 1;
                continue;
            }
            if !id.is_gc_managed() {
                continue;
            }
            let text = strings.get(id).and_then(JsStringData::ascii_bytes)?;
            if !chunks::push_tiny_bytes(bytes, &mut len, text) {
                return None;
            }
            continue;
        }
        if !value.is_nullish() && !push_tiny_non_string_join(bytes, &mut len, value) {
            return None;
        }
    }
    Some(len)
}

#[inline(always)]
fn fill_short_i32(items: &[i32], sep: &[u8], bytes: &mut [u8; SHORT]) -> Option<usize> {
    let mut len = 0usize;
    for (index, &int) in items.iter().enumerate() {
        if index > 0 && !chunks::push_tiny_bytes(bytes, &mut len, sep) {
            return None;
        }
        if !chunks::push_tiny_i32(bytes, &mut len, int) {
            return None;
        }
    }
    Some(len)
}

/// Matches inline ASCII storage so short string-integer joins skip heap buffers.
/// Results above this length fall back to the general path.
pub(super) const SHORT_JOIN_MAX: usize = SHORT;

const KEY_NULL: u64 = u64::from_le_bytes([4, b'n', b'u', b'l', b'l', 0, 0, 0]);
const KEY_TRUE: u64 = u64::from_le_bytes([4, b't', b'r', b'u', b'e', 0, 0, 0]);
const KEY_FALSE: u64 = u64::from_le_bytes([5, b'f', b'a', b'l', b's', b'e', 0, 0]);

struct StringMeta<'a> {
    len: u32,
    ascii: bool,
    wide: bool,
    flat_ascii: Option<&'a [u8]>,
    tail_candidate: bool,
}

impl StringArena {
    pub(super) fn alloc_latin1(&mut self, bytes: Vec<u8>) -> StringId {
        let data = latin1_kind(bytes);
        self.alloc_data(data)
    }

    /// Like `intern_latin1`, but the string takes over the buffer.
    /// A caller that built it with the right capacity pays for one allocation instead of two.
    pub(crate) fn adopt_latin1(&mut self, bytes: Vec<u8>) -> StringId {
        if bytes.len() < 2 {
            return self.intern_latin1(&bytes);
        }
        self.alloc_latin1(bytes)
    }

    /// Stores a chunked rope leaf as `Latin1` with known ASCII traits, avoiding `from_utf8`.
    /// Short chunks still intern inline so tiny tails keep the canonical representation.
    pub(crate) fn adopt_latin1_chunk(&mut self, bytes: Vec<u8>, ascii: bool) -> StringId {
        debug_assert_eq!(bytes.is_ascii(), ascii);
        if bytes.len() <= SHORT {
            return if ascii {
                self.intern_ascii(&bytes)
            } else {
                self.intern_latin1(&bytes)
            };
        }
        self.alloc_data(JsStringData::latin1(bytes.into_boxed_slice(), ascii))
    }

    /// Stores an inline ASCII string without heap allocation or an `is_ascii` rescan.
    /// Empty and single-byte inputs return static ids; callers guarantee `len <= SHORT`.
    #[inline]
    pub(crate) fn alloc_short_ascii(&mut self, bytes: [u8; SHORT], len: u8) -> StringId {
        if len == 0 {
            return StringId::EMPTY;
        }
        if len == 1 {
            return StringId(u32::from(bytes[0]) + 1);
        }
        self.alloc_short_data(bytes, len)
    }

    /// Takes ownership of an ASCII `Vec<u8>` longer than `SHORT` without rescanning `is_ascii`.
    /// Converts directly to `AsciiLong` so longer case-map and replace results avoid copies.
    pub(crate) fn adopt_ascii(&mut self, bytes: Vec<u8>) -> StringId {
        debug_assert!(bytes.len() > SHORT && bytes.is_ascii());
        let data = match String::from_utf8(bytes) {
            Ok(text) => JsStringData::from_long_str(text),
            Err(error) => JsStringData::latin1(error.into_bytes().into_boxed_slice(), false),
        };
        self.alloc_data(data)
    }

    pub(crate) fn unit_text(&mut self, unit: u16) -> StringId {
        match u8::try_from(unit) {
            Ok(byte) => self.intern_latin1(&[byte]),
            Err(_) => self.intern_utf16(&[unit]),
        }
    }

    /// Returns `ToString` of a value when that neither runs code of the page nor throws.
    /// Objects, symbols and BigInts are left to the caller.
    pub(crate) fn primitive_text(&mut self, value: Value) -> Option<StringId> {
        if let Some(id) = value.as_string() {
            return Some(id);
        }
        if let Some(int) = value.as_i32() {
            if (0..=9).contains(&int) {
                return Some(StringId(u32::from(b'0' + int as u8) + 1));
            }
            if (10..=99).contains(&int) {
                let index = int as usize * 2;
                let (b0, b1) = (chunks::TWO_DIGITS[index], chunks::TWO_DIGITS[index + 1]);
                return Some(self.intern_pair_bytes(b0, b1));
            }
            let mut buf = [0u8; SHORT_JOIN_MAX];
            let mut len = 0;
            if chunks::push_tiny_i32(&mut buf, &mut len, int) {
                return Some(self.finish_short_buf(&buf, len));
            }
        }
        if let Some(flag) = value.as_bool() {
            return Some(self.intern_short_key(if flag { KEY_TRUE } else { KEY_FALSE }));
        }
        if value.is_null() {
            return Some(self.intern_short_key(KEY_NULL));
        }
        chunks::with_primitive_text(value, |text| self.intern_known_ascii(text))
    }

    pub(crate) fn concat(&mut self, left: StringId, right: StringId) -> Result<StringId, JsError> {
        if let Some(id) = self.concat_short_ascii(left, right) {
            return Ok(id);
        }
        if !left.is_gc_managed() && left != StringId::EMPTY {
            let byte = (left.0 - 1) as u8;
            if let Some(JsStringData::AsciiShort { hi, bytes, .. }) = self.get(right) {
                let len = usize::from(*hi >> 4);
                if len < SHORT {
                    let mut buf = [0u8; SHORT];
                    buf[0] = byte;
                    chunks::copy_up_to_16_raw(&mut buf[1..1 + len], &bytes[..len]);
                    return Ok(self.finish_short_buf(&buf, len + 1));
                }
            }
        }
        if !right.is_gc_managed() {
            let byte = (right.0 - 1) as u8;
            if !left.is_gc_managed() {
                return Ok(self.intern_pair_bytes((left.0 - 1) as u8, byte));
            }
            let (short, tail) = match self.get(left) {
                Some(JsStringData::AsciiShort { hi, bytes, .. }) => {
                    (Some((*hi >> 4, *bytes)), false)
                }
                Some(JsStringData::Slice { .. } | JsStringData::Rope { .. }) => (None, true),
                _ => (None, false),
            };
            if let Some((len_hi, mut buf)) = short {
                let len = usize::from(len_hi);
                if len < SHORT {
                    buf[len] = byte;
                    return Ok(self.finish_short_buf(&buf, len + 1));
                }
                let data = JsStringData::rope(left, right, (SHORT + 1) as u32, true, false);
                return Ok(self.alloc_data(data));
            }
            if tail {
                let id = self.append_tail_byte(left, byte);
                if id != StringId::EMPTY {
                    return Ok(id);
                }
            }
        }
        let a = chunks::string_meta(self, left);
        if a.len == 0 {
            return Ok(right);
        }
        let b = chunks::string_meta(self, right);
        if b.len == 0 {
            return Ok(left);
        }
        let Some(total) = a
            .len
            .checked_add(b.len)
            .filter(|&len| len <= self.max_string_units())
        else {
            return Err(invalid_string_length());
        };
        if total > SHORT_CONCAT {
            let (a_ascii, a_wide, b_ascii, b_wide, b_len) =
                (a.ascii, a.wide, b.ascii, b.wide, b.len);
            if a.tail_candidate && !a_wide && !b_wide && b_len <= TAIL_APPEND_MAX {
                let id = self.append_tail_short(left, right, b_ascii);
                if id != StringId::EMPTY {
                    return Ok(id);
                }
            }
            let data = JsStringData::rope(left, right, total, a_ascii && b_ascii, a_wide || b_wide);
            return Ok(self.alloc_data(data));
        }
        if let (Some(ab), Some(bb)) = (a.flat_ascii, b.flat_ascii) {
            let mut buf = [0u8; SHORT_JOIN_MAX];
            let mut pos = 0;
            chunks::copy_short(&mut buf, &mut pos, ab);
            chunks::copy_short(&mut buf, &mut pos, bb);
            return Ok(self.finish_short_buf(&buf, total as usize));
        }
        Ok(chunks::concat_long(self, left, right))
    }

    #[inline(always)]
    pub(super) fn finish_short_buf(&mut self, buf: &[u8; SHORT], total: usize) -> StringId {
        if total > super::short_cache::MAX_LEN {
            return self.alloc_short_ascii(*buf, total as u8);
        }
        self.intern_short_cached(buf, total)
    }

    fn add_ascii_i32(&mut self, left: Value, right: Value) -> Option<StringId> {
        let (str_id, int, str_first) =
            if let (Some(id), Some(int)) = (left.as_string(), right.as_i32()) {
                (id, int, true)
            } else if let (Some(int), Some(id)) = (left.as_i32(), right.as_string()) {
                (id, int, false)
            } else {
                return None;
            };
        let mut buf = [0u8; SHORT_JOIN_MAX];
        let len = chunks::write_ascii_i32(self, str_id, int, str_first, &mut buf)?;
        if len == 1 {
            return Some(StringId(u32::from(buf[0]) + 1));
        }
        if len <= super::short_cache::MAX_LEN {
            return Some(self.intern_short_cached(&buf, len));
        }
        Some(self.alloc_short_ascii(buf, len as u8))
    }

    /// Computes `left + right` when one side is a string and the other one is a primitive that
    /// always converts. `None` leaves the operands untouched for the complete algorithm.
    pub(crate) fn add_primitives(
        &mut self,
        left: Value,
        right: Value,
    ) -> Option<Result<StringId, JsError>> {
        if let (Some(left), Some(right)) = (left.as_string(), right.as_string()) {
            return Some(self.concat(left, right));
        }
        if let Some(id) = self.add_ascii_i32(left, right) {
            return Some(Ok(id));
        }
        let text = left.as_string().or(right.as_string())?;
        if self.len(text) > SHORT_CONCAT {
            let left = self.primitive_text(left)?;
            let right = self.primitive_text(right)?;
            return Some(self.concat(left, right));
        }
        let mut out = TextBuilder::default();
        let known = out.push_primitive(self, left) && out.push_primitive(self, right);
        known.then(|| Ok(out.finish(self)))
    }

    /// Joins the parts of an addition chain when all are short ASCII primitives.
    /// Falls back to `join_add_slow` for longer text or any other kind of value.
    pub(crate) fn join_add_fast(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut scratch = core::mem::take(&mut self.scratch);
        if scratch.len() < SHORT_TEMPLATE {
            scratch.resize(SHORT_TEMPLATE, 0);
        }
        let mut len = 0usize;
        let mut ok = true;
        if let Some(bytes) = scratch.first_chunk_mut::<SHORT_TEMPLATE>() {
            for &part in parts {
                if !chunks::push_tiny_part(self, bytes, &mut len, part) {
                    ok = false;
                    break;
                }
            }
        } else {
            ok = false;
        }
        if !ok {
            self.scratch = scratch;
            return chunks::join_add_slow(self, parts);
        }
        let res = self.finish_ascii_join(&scratch[..len]);
        self.scratch = scratch;
        res
    }

    fn finish_ascii_join(&mut self, bytes: &[u8]) -> Option<StringId> {
        let len = bytes.len();
        if len == 0 {
            return Some(StringId::EMPTY);
        }
        if len == 1 {
            return Some(StringId(u32::from(bytes[0]) + 1));
        }
        if (2..=super::short_cache::MAX_LEN).contains(&len) {
            let mut buf = [0u8; SHORT_JOIN_MAX];
            chunks::copy_up_to_16_raw(&mut buf[..len], bytes);
            return Some(self.intern_short_cached(&buf, len));
        }
        if len <= SHORT {
            return JsStringData::short_ascii(bytes).map(|data| self.alloc_data(data));
        }
        let data = JsStringData::latin1(bytes.to_vec().into_boxed_slice(), true);
        Some(self.alloc_data(data))
    }

    /// Joins the parts of a template directly in an inline buffer when all parts are short
    /// ASCII or integers, falling back to `TextBuilder` otherwise.
    pub(crate) fn short_template(&mut self, parts: &[Value]) -> Option<StringId> {
        if self.unswept.is_none() {
            let Self {
                dynamic, nursery, ..
            } = self;
            let slot = nursery.get_or_insert_with(Box::default);
            if let Some((start, raw_dst)) = slot.reserve_mut(TEMPLATE_INLINE)
                && let Some(dst) = raw_dst.first_chunk_mut::<TEMPLATE_INLINE>()
            {
                let mut len = 0usize;
                let mut ok = true;
                for &part in parts {
                    if !chunks::push_tiny_part_dynamic(dynamic, dst, &mut len, part) {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    if len == 0 {
                        return Some(StringId::EMPTY);
                    }
                    if len == 1 {
                        return Some(StringId(u32::from(dst[0]) + 1));
                    }
                    if len > SHORT {
                        slot.commit(len);
                        return Some(self.alloc_nursery_slice(start, len as u32, true));
                    }
                    let mut short_buf = [0u8; SHORT];
                    chunks::copy_up_to_16_raw(&mut short_buf[..len], &dst[..len]);
                    return Some(self.alloc_short_data(short_buf, len as u8));
                }
            }
        }
        self.short_template_fallback(parts)
    }

    #[cold]
    #[inline(never)]
    fn short_template_fallback(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut bytes = [0u8; TEMPLATE_INLINE];
        let mut len = 0usize;
        for &part in parts {
            if !chunks::push_tiny_part(self, &mut bytes, &mut len, part) {
                return self.short_template_slow(parts);
            }
        }
        if len == 0 {
            return Some(StringId::EMPTY);
        }
        if len == 1 {
            return Some(StringId(u32::from(bytes[0]) + 1));
        }
        if len > SHORT {
            return Some(self.alloc_nursery_or_latin1(&bytes[..len], true));
        }
        JsStringData::short_ascii(&bytes[..len]).map(|data| self.alloc_data(data))
    }

    #[optimize(size)]
    #[inline(never)]
    fn short_template_slow(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut out = TextBuilder::default();
        for &part in parts {
            let long = |id| self.len(id) as usize > SHORT_TEMPLATE;
            if part.as_string().is_some_and(long) || !out.push_primitive(self, part) {
                return None;
            }
            if out.len() > SHORT_TEMPLATE {
                return None;
            }
        }
        Some(out.finish(self))
    }

    /// Joins short ASCII or integer elements directly in an inline 12-byte buffer, returning the
    /// string id and written unit count. Returns `None` on overflow, holes, non-ASCII, or objects.
    #[inline(always)]
    pub(crate) fn join_short_ascii(
        &mut self,
        kind: &crate::heap::ElementsKind,
        separator: Value,
    ) -> Option<(StringId, usize)> {
        let sep_one = if separator.is_undefined() {
            Some(b',')
        } else {
            let id = separator.as_string()?;
            (!id.is_gc_managed() && id.0 != 0).then(|| (id.0 - 1) as u8)
        };
        let mut bytes = [0u8; SHORT];
        let len = match kind {
            crate::heap::ElementsKind::Empty => return Some((StringId::EMPTY, 0)),
            crate::heap::ElementsKind::InlineValue(item) => {
                let mut sep_byte = [0u8; 1];
                if sep_one.is_none() {
                    chunks::sep_ascii(self, separator, &mut sep_byte)?;
                }
                if item.is_nullish() {
                    return Some((StringId::EMPTY, 0));
                }
                if let Some(id) = item.as_string() {
                    return Some((id, self.len(id) as usize));
                }
                let mut len = 0usize;
                if !push_tiny_non_string_join(&mut bytes, &mut len, *item) {
                    return None;
                }
                len
            }
            crate::heap::ElementsKind::PackedValues(items) => {
                if let [item] = items.as_slice() {
                    let mut sep_byte = [0u8; 1];
                    if sep_one.is_none() {
                        chunks::sep_ascii(self, separator, &mut sep_byte)?;
                    }
                    if item.is_nullish() {
                        return Some((StringId::EMPTY, 0));
                    }
                    if let Some(id) = item.as_string() {
                        return Some((id, self.len(id) as usize));
                    }
                    let mut len = 0usize;
                    if !push_tiny_non_string_join(&mut bytes, &mut len, *item) {
                        return None;
                    }
                    len
                } else if let Some(byte) = sep_one {
                    if items.is_empty() {
                        return Some((StringId::EMPTY, 0));
                    }
                    fill_short_values_byte_sep(self, items, byte, &mut bytes)?
                } else {
                    let mut sep_byte = [0u8; 1];
                    let sep = chunks::sep_ascii(self, separator, &mut sep_byte)?;
                    if items.is_empty() {
                        return Some((StringId::EMPTY, 0));
                    }
                    let mut len = 0usize;
                    if !fill_short_values(self, items, sep, &mut bytes, &mut len) {
                        return None;
                    }
                    len
                }
            }
            crate::heap::ElementsKind::PackedI32(items) => {
                let mut sep_byte = [0u8; 1];
                let sep = chunks::sep_ascii(self, separator, &mut sep_byte)?;
                if items.is_empty() {
                    return Some((StringId::EMPTY, 0));
                }
                fill_short_i32(items, sep, &mut bytes)?
            }
            crate::heap::ElementsKind::InlineI32 { len: count, data } => {
                let mut sep_byte = [0u8; 1];
                let sep = chunks::sep_ascii(self, separator, &mut sep_byte)?;
                let items = crate::heap::ElementsKind::inline_i32_slice(*count, data);
                fill_short_i32(items, sep, &mut bytes)?
            }
            _ => return None,
        };
        if len == 0 {
            return Some((StringId::EMPTY, 0));
        }
        if len == 1 {
            return Some((StringId(u32::from(bytes[0]) + 1), 1));
        }
        let data = JsStringData::ascii_short(bytes, len as u8);
        Some((self.alloc_data(data), len))
    }
}

#[cfg(test)]
#[path = "build_tests.rs"]
mod tests;
