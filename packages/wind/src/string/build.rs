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

enum Units {
    Latin1(SmallVec<[u8; 64]>),
    Utf16(Vec<u16>),
}

/// Text in JS code units, one byte each until a unit above U+00FF arrives. Nothing goes through
/// UTF-8, so lone surrogates survive.
pub(crate) struct TextBuilder {
    units: Units,
    chunks: Option<Box<chunks::Latin1Chunks>>,
    ascii: bool,
}

impl Default for TextBuilder {
    fn default() -> Self {
        Self {
            units: Units::Latin1(SmallVec::new()),
            chunks: None,
            ascii: true,
        }
    }
}

impl TextBuilder {
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        Self {
            units: Units::Latin1(SmallVec::with_capacity(bytes)),
            chunks: None,
            ascii: true,
        }
    }

    pub(crate) fn try_reserve(&mut self, more: usize) -> bool {
        if self.len().saturating_add(more) > super::MAX_STRING_UNITS as usize {
            return false;
        }
        match &mut self.units {
            Units::Latin1(bytes) => {
                let limit = bytes.capacity().max(CHUNK_BYTES);
                let needed = bytes.len().saturating_add(more).min(limit);
                if needed <= bytes.capacity() {
                    return true;
                }
                if !bytes.spilled() {
                    return bytes.try_reserve(needed - bytes.len()).is_ok();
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
            Units::Latin1(bytes) => self.chunks.as_ref().map_or(0, |c| c.prefix) + bytes.len(),
            Units::Utf16(units) => units.len(),
        }
    }

    pub(crate) fn as_text(&mut self) -> Text<'_> {
        if let Some(state) = self.chunks.take()
            && let Units::Latin1(cur) = &mut self.units
        {
            chunks::flatten_latin1(state, cur);
        }
        match &self.units {
            Units::Latin1(bytes) => Text::Latin1(bytes),
            Units::Utf16(units) => Text::Utf16(units),
        }
    }

    pub(crate) fn push_text(&mut self, text: Text<'_>) {
        if let (Units::Latin1(_), Text::Utf16(units)) = (&self.units, text) {
            self.widen_to_utf16(units.len());
        }
        match (&mut self.units, text) {
            // Separators, digits and most parts of a template are a few bytes, and a bulk copy in
            // Wasm leaves the compiled code even for one.
            (Units::Latin1(out), Text::Latin1(&[byte])) => {
                if byte >= 0x80 {
                    self.ascii = false;
                }
                if out.len() == out.capacity() {
                    chunks::push_byte_grow(&mut self.chunks, out, byte);
                    return;
                }
                out.push(byte);
            }
            (Units::Latin1(_), Text::Latin1(bytes)) => self.push_latin1(bytes),
            (Units::Utf16(out), Text::Latin1(bytes)) => {
                out.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            (Units::Utf16(out), Text::Utf16(units)) => out.extend_from_slice(units),
            (Units::Latin1(_), Text::Utf16(_)) => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn widen_to_utf16(&mut self, extra: usize) {
        let prev = core::mem::replace(&mut self.units, Units::Latin1(SmallVec::new()));
        let Units::Latin1(bytes) = prev else {
            self.units = prev;
            return;
        };
        let wide = if let Some(state) = self.chunks.take() {
            chunks::widen_latin1_chunks(state, bytes, extra)
        } else {
            let mut wide = Vec::with_capacity(bytes.capacity().max(bytes.len() + extra));
            wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            wide
        };
        self.units = Units::Utf16(wide);
    }

    #[inline(always)]
    #[cfg(test)]
    pub(crate) fn push_byte(&mut self, byte: u8) {
        if byte >= 0x80 {
            self.ascii = false;
        }
        match &mut self.units {
            Units::Latin1(out) => {
                if out.len() == out.capacity() {
                    chunks::push_byte_grow(&mut self.chunks, out, byte);
                    return;
                }
                out.push(byte);
            }
            Units::Utf16(out) => out.push(u16::from(byte)),
        }
    }

    #[inline(always)]
    pub(crate) fn push_latin1(&mut self, bytes: &[u8]) {
        if self.ascii && !bytes.is_ascii() {
            self.ascii = false;
        }
        let Units::Latin1(out) = &mut self.units else {
            self.push_text(Text::Latin1(bytes));
            return;
        };
        if bytes.len() > out.capacity() - out.len() {
            chunks::push_latin1_grow(&mut self.chunks, out, bytes);
            return;
        }
        if bytes.len() <= FEW {
            for &byte in bytes {
                out.push(byte);
            }
        } else {
            out.extend_from_slice(bytes);
        }
    }

    #[inline(always)]
    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        let Units::Latin1(out) = &mut self.units else {
            self.push_text(Text::Latin1(bytes));
            return;
        };
        if bytes.len() > out.capacity() - out.len() {
            chunks::push_latin1_grow(&mut self.chunks, out, bytes);
            return;
        }
        if bytes.len() <= FEW {
            for &byte in bytes {
                out.push(byte);
            }
        } else {
            out.extend_from_slice(bytes);
        }
    }

    pub(crate) fn push_string(&mut self, strings: &StringArena, id: StringId) {
        if let Some(data) = strings.get(id)
            && let StringKind::Ascii(text) = &data.kind
        {
            return self.push_ascii(text.as_bytes());
        }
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
        with_primitive_text(value, |text| self.push_ascii(text)).is_some()
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        match &mut self.units {
            Units::Latin1(bytes) => {
                if self.chunks.is_some() {
                    chunks::truncate_chunks(&mut self.chunks, bytes, len);
                } else {
                    bytes.truncate(len);
                }
            }
            Units::Utf16(units) => units.truncate(len),
        }
    }

    pub(crate) fn finish(self, strings: &mut StringArena) -> StringId {
        match (self.units, self.chunks) {
            (Units::Latin1(bytes), Some(state)) => {
                chunks::finish_latin1_chunks(strings, state, bytes, self.ascii)
            }
            (Units::Latin1(bytes), None) if self.ascii => {
                if bytes.spilled() && bytes.len() > SHORT {
                    strings.adopt_ascii(bytes.into_vec())
                } else {
                    strings.intern_ascii(&bytes)
                }
            }
            (Units::Latin1(bytes), None) if bytes.spilled() => {
                strings.adopt_latin1(bytes.into_vec())
            }
            (Units::Latin1(bytes), None) => strings.intern_latin1(&bytes),
            (Units::Utf16(units), _) => strings.intern_utf16(&units),
        }
    }

    #[optimize(size)]
    pub(crate) fn into_lossy_string(self) -> String {
        match (self.units, self.chunks) {
            (Units::Latin1(bytes), Some(state)) => chunks::chunks_to_lossy_string(state, bytes),
            (Units::Latin1(bytes), None) => bytes.iter().map(|&byte| char::from(byte)).collect(),
            (Units::Utf16(units), _) => String::from_utf16_lossy(&units),
        }
    }
}

/// Formats numbers, booleans, `undefined` and `null` on the stack. All of them are ASCII, and
/// most of these texts become a part of something longer right away.
fn with_primitive_text<T>(value: Value, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    if let Some(int) = value.as_i32() {
        return Some(read(int_digits(int, 10, &mut [0; INT_DIGITS])));
    }
    if value.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        return Some(read(buffer.format(value.as_f64_unchecked()).as_bytes()));
    }
    let text: &[u8] = match value.as_bool() {
        Some(true) => b"true",
        Some(false) => b"false",
        None if value.is_undefined() => b"undefined",
        None if value.is_null() => b"null",
        None => return None,
    };
    Some(read(text))
}

/// Bytes above 0x7F are characters of their own here, even where they look like UTF-8, so only
/// ASCII may be stored as Rust text.
pub(super) fn latin1_kind(bytes: Vec<u8>) -> StringKind {
    if !bytes.is_ascii() {
        return StringKind::Latin1(bytes.into_boxed_slice());
    }
    match String::from_utf8(bytes) {
        Ok(text) if text.len() > SHORT => StringKind::Ascii(AsciiText::from_long_str(text)),
        Ok(text) => StringKind::Ascii(AsciiText::from_ascii(&text)),
        Err(error) => StringKind::Latin1(error.into_bytes().into_boxed_slice()),
    }
}

#[inline(always)]
fn push_tiny_bytes<const N: usize>(out: &mut [u8; N], len: &mut usize, src: &[u8]) -> bool {
    let start = *len;
    let end = start + src.len();
    let Some(dst) = out.get_mut(start..end) else {
        return false;
    };
    for (slot, &byte) in dst.iter_mut().zip(src) {
        *slot = byte;
    }
    *len = end;
    true
}

fn push_tiny_i32<const N: usize>(out: &mut [u8; N], len: &mut usize, value: i32) -> bool {
    let mut rest = value.unsigned_abs();
    let digits = match rest {
        0..=9 => 1,
        10..=99 => 2,
        100..=999 => 3,
        1_000..=9_999 => 4,
        10_000..=99_999 => 5,
        100_000..=999_999 => 6,
        1_000_000..=9_999_999 => 7,
        10_000_000..=99_999_999 => 8,
        100_000_000..=999_999_999 => 9,
        _ => 10,
    };
    let end = *len + usize::from(value < 0) + digits;
    if end > N {
        return false;
    }
    if value < 0 {
        out[*len] = b'-';
    }
    let mut pos = end;
    for _ in 0..digits {
        pos -= 1;
        out[pos] = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    *len = end;
    true
}

fn push_tiny_part<const N: usize>(
    strings: &StringArena,
    out: &mut [u8; N],
    len: &mut usize,
    part: Value,
) -> bool {
    if let Some(id) = part.as_string() {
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
        let Some(StringKind::Ascii(text)) = strings.get(id).map(|data| &data.kind) else {
            return false;
        };
        return push_tiny_bytes(out, len, text.as_bytes());
    }
    if let Some(int) = part.as_i32() {
        return push_tiny_i32(out, len, int);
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
        return push_tiny_i32(out, len, int);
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

#[inline(always)]
fn push_tiny_non_string_join(out: &mut [u8; SHORT], len: &mut usize, value: Value) -> bool {
    if let Some(int) = value.as_i32() {
        return push_tiny_i32(out, len, int);
    }
    if let Some(flag) = value.as_bool() {
        return push_tiny_bytes(out, len, if flag { b"true" } else { b"false" });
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
            let StringKind::Ascii(text) = &strings.get(id)?.kind else {
                return None;
            };
            if !push_tiny_bytes(bytes, &mut len, text.as_bytes()) {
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
        if index > 0 && !push_tiny_bytes(bytes, &mut len, sep) {
            return None;
        }
        if !push_tiny_i32(bytes, &mut len, int) {
            return None;
        }
    }
    Some(len)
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

#[cold]
#[inline(never)]
fn concat_long(arena: &mut StringArena, left: StringId, right: StringId) -> StringId {
    let mut out = TextBuilder::default();
    out.push_string(arena, left);
    out.push_string(arena, right);
    out.finish(arena)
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
            if push_tiny_i32(&mut buf, &mut len, int) {
                if len <= super::short_cache::MAX_LEN {
                    return Some(self.intern_short_cached(&buf, len));
                }
                let text = AsciiText::from_short_ascii(buf, len as u8);
                return Some(self.alloc_with_ascii(StringKind::Ascii(text), true));
            }
        }
        with_primitive_text(value, |text| self.intern_latin1(text))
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
        Ok(concat_long(self, left, right))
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
        let mut bytes = [0u8; 64];
        let mut len = 0usize;
        for &part in parts {
            if !push_tiny_part(self, &mut bytes, &mut len, part) {
                return self.join_add_slow(parts);
            }
        }
        if len == 0 {
            return Some(StringId::EMPTY);
        }
        if len == 1 {
            return Some(StringId(u32::from(bytes[0]) + 1));
        }
        if (2..=super::short_cache::MAX_LEN).contains(&len) {
            let mut buf = [0u8; SHORT_JOIN_MAX];
            buf[..len].copy_from_slice(&bytes[..len]);
            return Some(self.intern_short_cached(&buf, len));
        }
        if len <= SHORT {
            return AsciiText::short_ascii(&bytes[..len])
                .map(|text| self.alloc_with_ascii(StringKind::Ascii(text), true));
        }
        core::str::from_utf8(&bytes[..len]).ok().map(|text| {
            let ascii = AsciiText::from_ascii(text);
            self.alloc_with_ascii(StringKind::Ascii(ascii), true)
        })
    }

    #[inline(never)]
    fn join_add_slow(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut out = TextBuilder::default();
        let mut long = false;
        for &part in parts {
            if part
                .as_string()
                .is_some_and(|id| self.len(id) as usize > SHORT_TEMPLATE)
            {
                long = true;
                break;
            }
            if !out.push_primitive(self, part) {
                return None;
            }
            if out.len() > SHORT_TEMPLATE {
                long = true;
                break;
            }
        }
        if !long {
            return Some(out.finish(self));
        }
        let mut acc: Option<StringId> = None;
        for &part in parts {
            let id = self.primitive_text(part)?;
            acc = Some(match acc {
                Some(left) => self.concat(left, id).ok()?,
                None => id,
            });
        }
        Some(acc.unwrap_or(StringId::EMPTY))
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
                    sep_ascii(self, separator, &mut sep_byte)?;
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
                        sep_ascii(self, separator, &mut sep_byte)?;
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
                    let sep = sep_ascii(self, separator, &mut sep_byte)?;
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
                let sep = sep_ascii(self, separator, &mut sep_byte)?;
                if items.is_empty() {
                    return Some((StringId::EMPTY, 0));
                }
                fill_short_i32(items, sep, &mut bytes)?
            }
            crate::heap::ElementsKind::InlineI32 { len: count, data } => {
                let mut sep_byte = [0u8; 1];
                let sep = sep_ascii(self, separator, &mut sep_byte)?;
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
        let text = AsciiText::from_short_ascii(bytes, len as u8);
        Some((self.alloc_with_ascii(StringKind::Ascii(text), true), len))
    }
}

#[cfg(test)]
#[path = "build_tests.rs"]
mod tests;
