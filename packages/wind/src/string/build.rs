// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! New text put together from pieces. Every piece goes straight into its place, because most
//! results are so short that one temporary string costs more than all the copying.

use smallvec::{SmallVec, smallvec};

use super::ascii::{AsciiText, SHORT};
use super::text::Text;
use super::{Pending, StringArena, StringKind};
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::error::{ErrorKind, JsError};
use crate::value::{StringId, Value};

/// Longest result that `+` copies. Such short text is nearly always read, as a property name or in
/// a comparison. Copying longer text costs a `malloc`, for results that are often only joined on.
const SHORT_CONCAT: u32 = 12;

/// Longest template result that is copied. A template joins several pieces at once, so it can
/// copy more than `+` before one rope for each piece would be cheaper.
const SHORT_TEMPLATE: usize = 256;

/// Up to here, one byte after the other is faster than a bulk copy.
const FEW: usize = 8;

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
const UTF16_SENTINEL: u8 = u8::MAX;

enum Units {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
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

    pub(crate) fn try_reserve(&mut self, more: usize) -> bool {
        if self.len().saturating_add(more) > super::MAX_STRING_UNITS as usize {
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
        }
    }

    pub(crate) fn push_text(&mut self, text: Text<'_>) {
        if self.buf_len != UTF16_SENTINEL
            && let Text::Utf16(units) = text
        {
            self.widen_to_utf16(units.len());
        }
        match text {
            Text::Latin1(&[byte]) => self.push_byte(byte),
            Text::Latin1(bytes) => self.push_latin1(bytes),
            Text::Utf16(units) => {
                if let Units::Utf16(out) = &mut self.units {
                    out.extend_from_slice(units);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn widen_to_utf16(&mut self, extra: usize) {
        let tail = if self.buf_len == UTF16_SENTINEL {
            0
        } else {
            usize::from(self.buf_len)
        };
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
        match &mut self.units {
            Units::Latin1(out) => {
                chunks::flush_block_64(&mut self.chunks, out, &self.buf);
                self.buf[0] = byte;
                self.buf_len = 1;
            }
            Units::Utf16(out) => out.push(u16::from(byte)),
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
        let Units::Latin1(out) = &mut self.units else {
            if let Units::Utf16(out) = &mut self.units {
                out.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            return;
        };
        let start = usize::from(self.buf_len);
        let room = STAGING - start;
        if !chunks::copy_slice_no_bulk(&mut self.buf[start..STAGING], &bytes[..room]) {
            self.ascii = false;
        }
        chunks::flush_block_64(&mut self.chunks, out, &self.buf);
        let mut rest = &bytes[room..];
        if rest.len() > 256 {
            if !chunks::push_latin1_grow(&mut self.chunks, out, rest) {
                self.ascii = false;
            }
            self.buf_len = 0;
            return;
        }
        while let Some((block, tail)) = rest.split_first_chunk::<STAGING>() {
            if !chunks::is_ascii_64(block) {
                self.ascii = false;
            }
            chunks::flush_block_64(&mut self.chunks, out, block);
            rest = tail;
        }
        if !chunks::copy_slice_no_bulk(&mut self.buf[..rest.len()], rest) {
            self.ascii = false;
        }
        self.buf_len = rest.len() as u8;
    }

    pub(crate) fn push_string(&mut self, strings: &StringArena, id: StringId) {
        if let Some(text) = strings.text(id) {
            return self.push_text(text);
        }
        let mut pending: SmallVec<[StringId; 16]> = smallvec![id];
        while let Some(id) = pending.pop() {
            if let Pending::Rope(left, right) = strings.pending_of(id) {
                pending.push(right);
                pending.push(left);
            } else if let Some(text) = strings.text(id) {
                self.push_text(text);
            }
        }
    }

    pub(crate) fn push_range(&mut self, strings: &StringArena, id: StringId, from: u32, len: u32) {
        match strings.text(id) {
            Some(text) => self.push_text(text.part(from, len)),
            None => self.push_text(Text::Utf16(&strings.code_units(id)).part(from, len)),
        }
    }

    /// Appends the result of `ToString` when that neither runs code of the page nor throws.
    /// Holes, objects, symbols and BigInts return false and write nothing.
    pub(crate) fn push_primitive(&mut self, strings: &StringArena, value: Value) -> bool {
        if let Some(id) = value.as_string() {
            self.push_string(strings, id);
            return true;
        }
        chunks::with_primitive_text(value, |text| self.push_text(Text::Latin1(text))).is_some()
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
        }
    }

    pub(crate) fn finish(mut self, strings: &mut StringArena) -> StringId {
        let mut out = match self.units {
            Units::Latin1(out) => out,
            Units::Utf16(units) => return strings.intern_utf16(&units),
        };
        let tail = usize::from(self.buf_len);
        if self.chunks.is_none() && out.is_empty() {
            let slice = &self.buf[..tail];
            if !self.ascii {
                return strings.intern_latin1(slice);
            }
            if slice.len() <= SHORT {
                return strings.intern_ascii(slice);
            }
            if let Ok(text) = core::str::from_utf8(slice) {
                return strings.intern_ascii_str(text);
            }
            return strings.intern_latin1(slice);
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
            return chunks::finish_latin1_chunks(strings, state, out, self.ascii);
        }
        if !self.ascii {
            return strings.adopt_latin1(out);
        }
        if out.len() <= SHORT {
            strings.intern_ascii(&out)
        } else {
            strings.adopt_ascii(out)
        }
    }

    #[optimize(size)]
    pub(crate) fn into_lossy_string(self) -> String {
        let tail = if self.buf_len == UTF16_SENTINEL {
            0
        } else {
            usize::from(self.buf_len)
        };
        match (self.units, self.chunks) {
            (Units::Latin1(bytes), Some(state)) => {
                let mut out = chunks::chunks_to_lossy_string(state, bytes);
                out.extend(self.buf[..tail].iter().map(|&byte| char::from(byte)));
                out
            }
            (Units::Latin1(bytes), None) => bytes
                .iter()
                .chain(&self.buf[..tail])
                .map(|&byte| char::from(byte))
                .collect(),
            (Units::Utf16(units), _) => String::from_utf16_lossy(&units),
        }
    }
}

pub(super) use chunks::latin1_kind;

#[inline(always)]
fn push_tiny_bytes<const N: usize>(out: &mut [u8; N], len: &mut usize, src: &[u8]) -> bool {
    let start = *len;
    let end = start + src.len();
    if end > N {
        return false;
    }
    if src.len() <= FEW {
        chunks::copy_up_to_8(&mut out[start..end], src);
    } else {
        chunks::copy_slice_no_bulk(&mut out[start..end], src);
    }
    *len = end;
    true
}

fn push_tiny_string<const N: usize>(
    strings: &StringArena,
    out: &mut [u8; N],
    len: &mut usize,
    id: StringId,
) -> bool {
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return true;
        }
        if *len >= N {
            return false;
        }
        out[*len] = (id.0 - 1) as u8;
        *len += 1;
        return true;
    }
    let Some(data) = strings.get(id) else {
        return false;
    };
    if !data.traits.is_ascii() {
        return false;
    }
    match &data.kind {
        StringKind::Ascii(text) => push_tiny_bytes(out, len, text.as_bytes()),
        StringKind::Latin1(raw) => push_tiny_bytes(out, len, raw),
        StringKind::Slice { .. } => {
            let Some(Text::Latin1(raw)) = strings.text(id) else {
                return false;
            };
            push_tiny_bytes(out, len, raw)
        }
        StringKind::Rope {
            left,
            right,
            len: rope_len,
        } => {
            if *len + *rope_len as usize > N {
                return false;
            }
            let (Some(Text::Latin1(a)), Some(Text::Latin1(b))) =
                (strings.text(*left), strings.text(*right))
            else {
                return false;
            };
            push_tiny_bytes(out, len, a) && push_tiny_bytes(out, len, b)
        }
        StringKind::Utf16(_) => false,
    }
}

fn push_tiny_part<const N: usize>(
    strings: &StringArena,
    out: &mut [u8; N],
    len: &mut usize,
    part: Value,
) -> bool {
    if let Some(id) = part.as_string() {
        return push_tiny_string(strings, out, len, id);
    }
    if let Some(int) = part.as_i32() {
        return chunks::push_tiny_i32(out, len, int);
    }
    if part.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        return push_tiny_bytes(out, len, buffer.format(part.as_f64_unchecked()).as_bytes());
    }
    let text: &[u8] = match part.as_bool() {
        Some(true) => b"true",
        Some(false) => b"false",
        None if part.is_undefined() => b"undefined",
        None if part.is_null() => b"null",
        None => return false,
    };
    push_tiny_bytes(out, len, text)
}

fn sep_ascii<'a>(
    strings: &'a StringArena,
    separator: Value,
    byte: &'a mut [u8; 1],
) -> Option<&'a [u8]> {
    if separator.is_undefined() {
        return Some(b",");
    }
    let id = separator.as_string()?;
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Some(b"");
        }
        byte[0] = (id.0 - 1) as u8;
        return Some(byte);
    }
    let StringKind::Ascii(text) = &strings.get(id)?.kind else {
        return None;
    };
    Some(text.as_bytes())
}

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
        let Some(StringKind::Ascii(text)) = strings.get(id).map(|data| &data.kind) else {
            return false;
        };
        return push_tiny_bytes(out, len, text.as_bytes());
    }
    if let Some(int) = value.as_i32() {
        return chunks::push_tiny_i32(out, len, int);
    }
    if let Some(flag) = value.as_bool() {
        return push_tiny_bytes(out, len, if flag { b"true" } else { b"false" });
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
        if index > 0 && !push_tiny_bytes(bytes, len, sep) {
            return false;
        }
        if !value.is_nullish() && !push_tiny_join_part(strings, bytes, len, value) {
            return false;
        }
    }
    true
}

/// Matches inline ASCII storage so short string-integer joins skip heap buffers.
/// Results above this length fall back to the general path.
pub(super) const SHORT_JOIN_MAX: usize = 14;

#[inline(always)]
fn copy_short(buf: &mut [u8; SHORT_JOIN_MAX], pos: &mut usize, bytes: &[u8]) {
    let end = *pos + bytes.len();
    buf[*pos..end].copy_from_slice(bytes);
    *pos = end;
}

fn write_ascii_i32(
    strings: &StringArena,
    str_id: StringId,
    int: i32,
    str_first: bool,
    buf: &mut [u8; SHORT_JOIN_MAX],
) -> Option<usize> {
    let src = if !str_id.is_gc_managed() {
        StringArena::static_latin1(str_id)?
    } else {
        let StringKind::Ascii(text) = &strings.get(str_id)?.kind else {
            return None;
        };
        text.as_bytes()
    };
    if src.len() > SHORT_CONCAT as usize {
        return None;
    }
    let mut digits_buf = [0u8; INT_DIGITS];
    let digits = int_digits(int, 10, &mut digits_buf);
    let total = src.len() + digits.len();
    if total > SHORT_JOIN_MAX {
        return None;
    }
    let mut pos = 0;
    if str_first {
        copy_short(buf, &mut pos, src);
        copy_short(buf, &mut pos, digits);
    } else {
        copy_short(buf, &mut pos, digits);
        copy_short(buf, &mut pos, src);
    }
    Some(total)
}

struct StringMeta<'a> {
    len: u32,
    ascii: bool,
    wide: bool,
    flat_ascii: Option<&'a [u8]>,
}

#[inline(always)]
fn string_meta(strings: &StringArena, id: StringId) -> StringMeta<'_> {
    if !id.is_gc_managed() {
        let bytes = StringArena::static_latin1(id).unwrap_or(&[]);
        return StringMeta {
            len: bytes.len() as u32,
            ascii: true,
            wide: false,
            flat_ascii: Some(bytes),
        };
    }
    let Some(data) = strings.get(id) else {
        return StringMeta {
            len: 0,
            ascii: true,
            wide: false,
            flat_ascii: None,
        };
    };
    let wide = match &data.kind {
        StringKind::Utf16(_) => true,
        StringKind::Rope { .. } => data.traits.is_wide(),
        StringKind::Slice { parent, .. } => parent.is_gc_managed() && strings.is_utf16(*parent),
        StringKind::Ascii(_) | StringKind::Latin1(_) => false,
    };
    let flat_ascii = match &data.kind {
        StringKind::Ascii(text) => Some(text.as_bytes()),
        _ => None,
    };
    StringMeta {
        len: data.kind.len(),
        ascii: data.traits.is_ascii(),
        wide,
        flat_ascii,
    }
}

impl StringArena {
    pub(super) fn alloc_latin1(&mut self, bytes: Vec<u8>) -> StringId {
        let kind = latin1_kind(bytes);
        let ascii = matches!(kind, StringKind::Ascii(_));
        self.alloc_with_ascii(kind, ascii)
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
    pub(super) fn adopt_latin1_chunk(&mut self, bytes: Vec<u8>, ascii: bool) -> StringId {
        debug_assert_eq!(bytes.is_ascii(), ascii);
        if bytes.len() <= SHORT {
            return if ascii {
                self.intern_ascii(&bytes)
            } else {
                self.intern_latin1(&bytes)
            };
        }
        self.alloc_with_ascii(StringKind::Latin1(bytes.into_boxed_slice()), ascii)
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
        let text = AsciiText::from_short_ascii(bytes, len);
        self.alloc_with_ascii(StringKind::Ascii(text), true)
    }

    /// Takes ownership of an ASCII `Vec<u8>` longer than `SHORT` without rescanning `is_ascii`.
    /// Converts directly to `Storage::Long` so longer case-map and replace results avoid copies.
    pub(crate) fn adopt_ascii(&mut self, bytes: Vec<u8>) -> StringId {
        debug_assert!(bytes.len() > SHORT && bytes.is_ascii());
        let kind = match String::from_utf8(bytes) {
            Ok(text) => StringKind::Ascii(AsciiText::from_long_str(text)),
            Err(error) => StringKind::Latin1(error.into_bytes().into_boxed_slice()),
        };
        let ascii = matches!(kind, StringKind::Ascii(_));
        self.alloc_with_ascii(kind, ascii)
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
            let mut buf = [0u8; SHORT_JOIN_MAX];
            let mut len = 0;
            if chunks::push_tiny_i32(&mut buf, &mut len, int) {
                if len <= super::short_cache::MAX_LEN {
                    return Some(self.intern_short_cached(&buf, len));
                }
                let text = AsciiText::from_short_ascii(buf, len as u8);
                return Some(self.alloc_with_ascii(StringKind::Ascii(text), true));
            }
        }
        chunks::with_primitive_text(value, |text| self.intern_latin1(text))
    }

    pub(crate) fn concat(&mut self, left: StringId, right: StringId) -> Result<StringId, JsError> {
        if left == StringId::EMPTY {
            return Ok(right);
        }
        if right == StringId::EMPTY {
            return Ok(left);
        }
        if !right.is_gc_managed() {
            if !left.is_gc_managed() {
                let mut buf = [0u8; SHORT_JOIN_MAX];
                buf[0] = (left.0 - 1) as u8;
                buf[1] = (right.0 - 1) as u8;
                return Ok(self.intern_short_cached(&buf, 2));
            }
            let id = self.append_tail_byte(left, (right.0 - 1) as u8);
            if id != StringId::EMPTY {
                return Ok(id);
            }
        }
        let a = string_meta(self, left);
        if a.len == 0 {
            return Ok(right);
        }
        let b = string_meta(self, right);
        if b.len == 0 {
            return Ok(left);
        }
        let Some(total) = a
            .len
            .checked_add(b.len)
            .filter(|&len| len <= super::MAX_STRING_UNITS)
        else {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
        };
        if total > SHORT_CONCAT {
            let (a_ascii, a_wide, b_ascii, b_wide, b_len) =
                (a.ascii, a.wide, b.ascii, b.wide, b.len);
            if !a_wide && !b_wide && b_len <= TAIL_APPEND_MAX {
                let id = self.append_tail_short(left, right, b_ascii);
                if id != StringId::EMPTY {
                    return Ok(id);
                }
            }
            let traits = super::key::Traits::new(a_ascii && b_ascii).with_wide(a_wide || b_wide);
            let kind = StringKind::Rope {
                left,
                right,
                len: total,
            };
            return Ok(self.alloc_with_traits(kind, traits));
        }
        if let (Some(ab), Some(bb)) = (a.flat_ascii, b.flat_ascii) {
            let mut buf = [0u8; SHORT_JOIN_MAX];
            let mut pos = 0;
            copy_short(&mut buf, &mut pos, ab);
            copy_short(&mut buf, &mut pos, bb);
            if total as usize <= super::short_cache::MAX_LEN {
                return Ok(self.intern_short_cached(&buf, total as usize));
            }
            return Ok(self.alloc_short_ascii(buf, total as u8));
        }
        Ok(chunks::concat_long(self, left, right))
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
        let len = write_ascii_i32(self, str_id, int, str_first, &mut buf)?;
        if len == 1 {
            return Some(StringId(u32::from(buf[0]) + 1));
        }
        if len <= super::short_cache::MAX_LEN {
            return Some(self.intern_short_cached(&buf, len));
        }
        Some(self.intern_latin1(&buf[..len]))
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
        if let Ok(bytes) = <&mut [u8; SHORT_TEMPLATE]>::try_from(scratch.as_mut_slice()) {
            for &part in parts {
                if !push_tiny_part(self, bytes, &mut len, part) {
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
            chunks::copy_slice_no_bulk(&mut buf[..len], bytes);
            return Some(self.intern_short_cached(&buf, len));
        }
        if len <= SHORT {
            return AsciiText::short_ascii(bytes)
                .map(|text| self.alloc_with_ascii(StringKind::Ascii(text), true));
        }
        core::str::from_utf8(bytes).ok().map(|text| {
            let ascii = AsciiText::from_ascii(text);
            self.alloc_with_ascii(StringKind::Ascii(ascii), true)
        })
    }

    /// Joins the parts of a template directly in an inline 14-byte buffer when all
    /// parts are short ASCII or integers, falling back to `TextBuilder` otherwise.
    pub(crate) fn short_template(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut bytes = [0u8; SHORT];
        let mut len = 0usize;
        for &part in parts {
            if !push_tiny_part(self, &mut bytes, &mut len, part) {
                return self.short_template_slow(parts);
            }
        }
        if len == 0 {
            return Some(StringId::EMPTY);
        }
        if len == 1 {
            return Some(StringId(u32::from(bytes[0]) + 1));
        }
        let text = AsciiText::from_short_ascii(bytes, len as u8);
        Some(self.alloc_with_ascii(StringKind::Ascii(text), true))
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

    /// Joins short ASCII or integer elements directly in an inline 14-byte buffer, returning the
    /// string id and written unit count. Returns `None` on overflow, holes, non-ASCII, or objects.
    pub(crate) fn join_short_ascii(
        &mut self,
        kind: &crate::heap::ElementsKind,
        separator: Value,
    ) -> Option<(StringId, usize)> {
        let mut sep_byte = [0u8; 1];
        let sep = sep_ascii(self, separator, &mut sep_byte)?;
        let mut bytes = [0u8; SHORT];
        let mut len = 0usize;
        match kind {
            crate::heap::ElementsKind::Empty => return Some((StringId::EMPTY, 0)),
            crate::heap::ElementsKind::PackedValues(items) => {
                if items.is_empty() {
                    return Some((StringId::EMPTY, 0));
                }
                if items.len() == 1 {
                    if items[0].is_nullish() {
                        return Some((StringId::EMPTY, 0));
                    }
                    if let Some(id) = items[0].as_string() {
                        return Some((id, self.len(id) as usize));
                    }
                }
                if !fill_short_values(self, items, sep, &mut bytes, &mut len) {
                    return None;
                }
            }
            crate::heap::ElementsKind::PackedI32(items) => {
                if items.is_empty() {
                    return Some((StringId::EMPTY, 0));
                }
                for (index, &int) in items.iter().enumerate() {
                    if index > 0 && !push_tiny_bytes(&mut bytes, &mut len, sep) {
                        return None;
                    }
                    if !chunks::push_tiny_i32(&mut bytes, &mut len, int) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        if len == 0 {
            return Some((StringId::EMPTY, 0));
        }
        if len == 1 {
            return Some((StringId(u32::from(bytes[0]) + 1), 1));
        }
        let text = AsciiText::from_short_ascii(bytes, len as u8);
        Some((self.alloc_with_ascii(StringKind::Ascii(text), true), len))
    }
}

#[cfg(test)]
#[path = "build_tests.rs"]
mod tests;
