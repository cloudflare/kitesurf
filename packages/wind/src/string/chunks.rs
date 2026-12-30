// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold helpers for chunked Latin-1 `TextBuilder` storage above `CHUNK_BYTES`.
//! Keeping completed chunks behind an optional box preserves the two-variant `Units` fast path.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use smallvec::SmallVec;

use super::super::JsStringData;
use super::super::Text;
use super::super::ascii::SHORT;
use super::CHUNK_BYTES;
use super::{SHORT_CONCAT, SHORT_JOIN_MAX, SHORT_TEMPLATE, StringMeta, TextBuilder};
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::string::StringArena;
use crate::value::{StringId, Value};

const HIGH_BITS_MASK: u64 = 0x8080_8080_8080_8080;

const fn two_digits() -> [u8; 200] {
    let mut out = [0u8; 200];
    let mut value = 0;
    while value < 100 {
        out[value * 2] = b'0' + (value / 10) as u8;
        out[value * 2 + 1] = b'0' + (value % 10) as u8;
        value += 1;
    }
    out
}

pub(super) const TWO_DIGITS: [u8; 200] = two_digits();

pub(super) struct Latin1Chunks {
    pub(super) chunks: Vec<Vec<u8>>,
    pub(super) prefix: usize,
}

#[cold]
#[inline(never)]
pub(super) fn concat_long(arena: &mut StringArena, left: StringId, right: StringId) -> StringId {
    let mut out = TextBuilder::default();
    out.push_string(arena, left);
    out.push_string(arena, right);
    out.finish(arena)
}

#[inline(never)]
pub(super) fn join_add_slow(arena: &mut StringArena, parts: &[Value]) -> Option<StringId> {
    let mut out = TextBuilder::default();
    let mut long = false;
    for &part in parts {
        if part
            .as_string()
            .is_some_and(|id| arena.len(id) as usize > SHORT_TEMPLATE)
        {
            long = true;
            break;
        }
        if !out.push_primitive(arena, part) {
            return None;
        }
        if out.len() > SHORT_TEMPLATE {
            long = true;
            break;
        }
    }
    if !long {
        return Some(out.finish(arena));
    }
    let mut acc: Option<StringId> = None;
    for &part in parts {
        let id = arena.primitive_text(part)?;
        acc = Some(match acc {
            Some(left) => arena.concat(left, id).ok()?,
            None => id,
        });
    }
    Some(acc.unwrap_or(StringId::EMPTY))
}

/// Copies `src` into `dst` (same length, `<= 256` B) without Wasm `memory.copy` or panics.
/// Returns `true` when every copied byte is ASCII so callers can skip a second scan.
pub(crate) fn copy_slice_no_bulk(mut dst: &mut [u8], mut src: &[u8]) -> bool {
    let mut acc = 0u64;
    while let Some((s, st)) = src.split_first_chunk::<8>() {
        let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<8>() else {
            break;
        };
        acc |= u64::from_ne_bytes(*s);
        *d = *s;
        src = st;
        dst = dt;
    }
    if let Some((s, st)) = src.split_first_chunk::<4>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<4>() {
            acc |= u64::from(u32::from_ne_bytes(*s));
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let Some((s, st)) = src.split_first_chunk::<2>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<2>() {
            acc |= u64::from(u16::from_ne_bytes(*s));
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        acc |= u64::from(b);
        *d = b;
    }
    (acc & HIGH_BITS_MASK) == 0
}

/// Copies up to 8 bytes with fixed-width operations so LLVM never emits `memory.copy`.
/// Returns `true` when every copied byte is ASCII.
#[inline(always)]
pub(crate) fn copy_up_to_8(mut dst: &mut [u8], mut src: &[u8]) -> bool {
    if let Some((s, _)) = src.split_first_chunk::<8>() {
        if let Some((d, _)) = dst.split_first_chunk_mut::<8>() {
            *d = *s;
        }
        return (u64::from_ne_bytes(*s) & HIGH_BITS_MASK) == 0;
    }
    let mut acc = 0u32;
    if let Some((s, st)) = src.split_first_chunk::<4>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<4>() {
            acc |= u32::from_ne_bytes(*s);
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let Some((s, st)) = src.split_first_chunk::<2>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<2>() {
            acc |= u32::from(u16::from_ne_bytes(*s));
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        acc |= u32::from(b);
        *d = b;
    }
    (acc & 0x8080_8080) == 0
}

#[inline(always)]
pub(super) fn copy_up_to_16_raw(dst: &mut [u8], src: &[u8]) {
    let n = src.len();
    if n >= 8 {
        if let (Some(&head), Some(&tail)) = (src.first_chunk::<8>(), src.last_chunk::<8>()) {
            if let Some(d) = dst.first_chunk_mut::<8>() {
                *d = head;
            }
            if let Some(d) = dst.last_chunk_mut::<8>() {
                *d = tail;
            }
        }
        return;
    }
    if n >= 4 {
        if let (Some(&head), Some(&tail)) = (src.first_chunk::<4>(), src.last_chunk::<4>()) {
            if let Some(d) = dst.first_chunk_mut::<4>() {
                *d = head;
            }
            if let Some(d) = dst.last_chunk_mut::<4>() {
                *d = tail;
            }
        }
        return;
    }
    if n >= 2 {
        if let (Some(&head), Some(&tail)) = (src.first_chunk::<2>(), src.last_chunk::<2>()) {
            if let Some(d) = dst.first_chunk_mut::<2>() {
                *d = head;
            }
            if let Some(d) = dst.last_chunk_mut::<2>() {
                *d = tail;
            }
        }
        return;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        *d = b;
    }
}

#[inline(always)]
pub(super) fn push_tiny_bytes<const N: usize>(
    out: &mut [u8; N],
    len: &mut usize,
    src: &[u8],
) -> bool {
    let start = *len;
    let end = start + src.len();
    if end > N {
        return false;
    }
    if src.len() <= 16 {
        copy_up_to_16_raw(&mut out[start..end], src);
    } else {
        out[start..end].copy_from_slice(src);
    }
    *len = end;
    true
}

pub(super) fn push_tiny_string<const N: usize>(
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
    if let Some(bytes) = data.ascii_bytes() {
        return push_tiny_bytes(out, len, bytes);
    }
    match data {
        JsStringData::Slice { .. } | JsStringData::Rope { .. } => {
            push_tiny_compound(strings, out, len, id)
        }
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn push_tiny_compound<const N: usize>(
    strings: &StringArena,
    out: &mut [u8; N],
    len: &mut usize,
    id: StringId,
) -> bool {
    let Some(data) = strings.get(id) else {
        return false;
    };
    if !data.is_ascii() {
        return false;
    }
    match data {
        JsStringData::Slice { .. } => {
            let Some(Text::Latin1(raw)) = strings.text(id) else {
                return false;
            };
            push_tiny_bytes(out, len, raw)
        }
        JsStringData::Rope {
            left,
            right,
            len: rope_len,
            ..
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
        _ => false,
    }
}

// Specializing on `N` gives each caller a single-caller inline loop with constant bounds;
// a shared slice helper turns into an out-of-line call per template part (~12% slower).
pub(super) fn push_tiny_part<const N: usize>(
    strings: &StringArena,
    out: &mut [u8; N],
    len: &mut usize,
    part: Value,
) -> bool {
    if let Some(id) = part.as_string() {
        return push_tiny_string(strings, out, len, id);
    }
    if let Some(int) = part.as_i32() {
        return push_tiny_i32(out, len, int);
    }
    if part.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        return push_tiny_bytes(out, len, buffer.format(part.as_f64_unchecked()).as_bytes());
    }
    push_tiny_other(out, len, part)
}

pub(super) fn push_tiny_part_dynamic<const N: usize>(
    dynamic: &crate::heap::Arena<JsStringData>,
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
        let raw = id.0 - super::super::DYNAMIC_ID_OFFSET;
        let Some(bytes) = dynamic.get_raw(raw).and_then(JsStringData::ascii_bytes) else {
            return false;
        };
        return push_tiny_bytes(out, len, bytes);
    }
    if let Some(int) = part.as_i32() {
        return push_tiny_i32(out, len, int);
    }
    if part.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        return push_tiny_bytes(out, len, buffer.format(part.as_f64_unchecked()).as_bytes());
    }
    push_tiny_other(out, len, part)
}

#[cold]
#[inline(never)]
fn push_tiny_other<const N: usize>(out: &mut [u8; N], len: &mut usize, part: Value) -> bool {
    let text: &[u8] = match part.as_bool() {
        Some(true) => b"true",
        Some(false) => b"false",
        None if part.is_undefined() => b"undefined",
        None if part.is_null() => b"null",
        None => return false,
    };
    push_tiny_bytes(out, len, text)
}

pub(super) fn sep_ascii<'a>(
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
    strings.get(id).and_then(JsStringData::ascii_bytes)
}

#[inline(always)]
pub(super) fn copy_short(buf: &mut [u8; SHORT_JOIN_MAX], pos: &mut usize, bytes: &[u8]) {
    let end = *pos + bytes.len();
    copy_up_to_16_raw(&mut buf[*pos..end], bytes);
    *pos = end;
}

pub(super) fn write_ascii_i32(
    strings: &StringArena,
    str_id: StringId,
    int: i32,
    str_first: bool,
    buf: &mut [u8; SHORT_JOIN_MAX],
) -> Option<usize> {
    let src = if !str_id.is_gc_managed() {
        StringArena::static_latin1(str_id)?
    } else {
        strings.get(str_id).and_then(JsStringData::ascii_bytes)?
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

#[inline(always)]
pub(super) fn string_meta(strings: &StringArena, id: StringId) -> StringMeta<'_> {
    if !id.is_gc_managed() {
        let bytes = StringArena::static_latin1(id).unwrap_or(&[]);
        return StringMeta {
            len: bytes.len() as u32,
            ascii: true,
            wide: false,
            flat_ascii: Some(bytes),
            tail_candidate: false,
        };
    }
    let Some(data) = strings.get(id) else {
        return StringMeta {
            len: 0,
            ascii: true,
            wide: false,
            flat_ascii: None,
            tail_candidate: false,
        };
    };
    let wide = match data {
        JsStringData::Utf16 { .. } => true,
        JsStringData::Rope { .. } => data.is_wide_flag(),
        JsStringData::Slice { parent, .. } => {
            *parent == super::super::WIDE_PARENT
                || (parent.is_gc_managed() && strings.is_utf16(*parent))
        }
        JsStringData::AsciiShort { .. }
        | JsStringData::AsciiLong { .. }
        | JsStringData::Latin1 { .. } => false,
    };
    let flat_ascii = data.ascii_bytes();
    StringMeta {
        len: data.len(),
        ascii: data.is_ascii(),
        wide,
        flat_ascii,
        tail_candidate: matches!(data, JsStringData::Slice { .. } | JsStringData::Rope { .. }),
    }
}

pub(super) fn push_tiny_i32<const N: usize>(
    out: &mut [u8; N],
    len: &mut usize,
    value: i32,
) -> bool {
    let start = *len;
    match value {
        0..=9 => {
            if start >= N {
                return false;
            }
            out[start] = b'0' + value as u8;
            *len = start + 1;
            true
        }
        10..=99 => {
            if start + 2 > N {
                return false;
            }
            let index = value as usize * 2;
            out[start] = TWO_DIGITS[index];
            out[start + 1] = TWO_DIGITS[index + 1];
            *len = start + 2;
            true
        }
        100..=9_999 => {
            let high = (value / 100) as usize;
            let low = (value % 100) as usize * 2;
            if high < 10 {
                if start + 3 > N {
                    return false;
                }
                out[start] = b'0' + high as u8;
                out[start + 1] = TWO_DIGITS[low];
                out[start + 2] = TWO_DIGITS[low + 1];
                *len = start + 3;
                return true;
            }
            if start + 4 > N {
                return false;
            }
            let hi = high * 2;
            out[start] = TWO_DIGITS[hi];
            out[start + 1] = TWO_DIGITS[hi + 1];
            out[start + 2] = TWO_DIGITS[low];
            out[start + 3] = TWO_DIGITS[low + 1];
            *len = start + 4;
            true
        }
        _ => push_tiny_i32_slow(out, len, value),
    }
}

#[cold]
#[inline(never)]
fn push_tiny_i32_slow<const N: usize>(out: &mut [u8; N], len: &mut usize, value: i32) -> bool {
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

/// Formats numbers, booleans, `undefined` and `null` on the stack. All of them are ASCII, and
/// most of these texts become a part of something longer right away.
pub(super) fn with_primitive_text<T>(value: Value, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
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
pub(crate) fn latin1_kind(bytes: Vec<u8>) -> JsStringData {
    if bytes.len() <= SHORT {
        return match JsStringData::short(&bytes) {
            Some(data) => data,
            None => JsStringData::latin1(bytes.into_boxed_slice(), false),
        };
    }
    if !bytes.is_ascii() {
        return JsStringData::latin1(bytes.into_boxed_slice(), false);
    }
    match String::from_utf8(bytes) {
        Ok(text) => JsStringData::from_long_str(text),
        Err(error) => JsStringData::latin1(error.into_bytes().into_boxed_slice(), false),
    }
}

#[inline]
pub(super) fn is_ascii_64(block: &[u8; 64]) -> bool {
    let mut acc = 0u64;
    for chunk in block.as_chunks::<8>().0 {
        acc |= u64::from_ne_bytes(*chunk);
    }
    (acc & HIGH_BITS_MASK) == 0
}

#[inline]
pub(super) fn flush_block_64(
    slot: &mut Option<Box<Latin1Chunks>>,
    out: &mut Vec<u8>,
    block: &[u8; 64],
) {
    if out.len() + 64 <= out.capacity() {
        out.extend_from_slice(block);
        return;
    }
    flush_block_64_slow(slot, out, block);
}

#[cold]
#[inline(never)]
fn flush_block_64_slow(slot: &mut Option<Box<Latin1Chunks>>, out: &mut Vec<u8>, block: &[u8; 64]) {
    let limit = out.capacity().max(CHUNK_BYTES);
    if out.len() + 64 <= limit {
        let cap = (out.len() + 64)
            .max(out.capacity().saturating_mul(2))
            .clamp(256, limit);
        out.reserve(cap - out.len());
        out.extend_from_slice(block);
        return;
    }
    push_latin1_chunked(slot, out, block);
}

#[cold]
#[inline(never)]
fn flush_latin1_chunk(slot: &mut Option<Box<Latin1Chunks>>, out: &mut Vec<u8>) {
    let done = core::mem::replace(out, Vec::with_capacity(CHUNK_BYTES));
    if done.is_empty() {
        return;
    }
    let state = slot.get_or_insert_with(|| {
        Box::new(Latin1Chunks {
            chunks: Vec::with_capacity(8),
            prefix: 0,
        })
    });
    state.prefix += done.len();
    state.chunks.push(done);
}

#[cold]
#[inline(never)]
pub(super) fn push_latin1_grow(
    slot: &mut Option<Box<Latin1Chunks>>,
    out: &mut Vec<u8>,
    bytes: &[u8],
) {
    let limit = out.capacity().max(CHUNK_BYTES);
    if out.len().saturating_add(bytes.len()) <= limit {
        let needed = out.len() + bytes.len();
        if needed > out.capacity() {
            let cap = needed
                .max(out.capacity().saturating_mul(2))
                .clamp(256, limit);
            out.reserve(cap - out.len());
        }
        out.extend_from_slice(bytes);
        return;
    }
    push_latin1_chunked(slot, out, bytes);
}

#[cold]
#[inline(never)]
fn push_latin1_chunked(slot: &mut Option<Box<Latin1Chunks>>, out: &mut Vec<u8>, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let limit = out.capacity().max(CHUNK_BYTES);
        let room = limit.saturating_sub(out.len()).min(bytes.len());
        if room > 0 {
            if out.len() + room > out.capacity() {
                out.reserve_exact(limit - out.len());
            }
            out.extend_from_slice(&bytes[..room]);
            bytes = &bytes[room..];
        }
        if !bytes.is_empty() {
            flush_latin1_chunk(slot, out);
        }
    }
}

#[allow(clippy::boxed_local)]
#[cold]
#[inline(never)]
pub(super) fn flatten_latin1(state: Box<Latin1Chunks>, cur: &mut Vec<u8>) {
    let mut flat = Vec::with_capacity(state.prefix + cur.len());
    for chunk in state.chunks {
        flat.extend_from_slice(&chunk);
    }
    flat.extend_from_slice(cur);
    *cur = flat;
}

#[allow(clippy::boxed_local)]
#[cold]
#[inline(never)]
pub(super) fn widen_latin1_chunks(
    state: Box<Latin1Chunks>,
    cur: Vec<u8>,
    extra: usize,
) -> Vec<u16> {
    let mut wide = Vec::with_capacity(state.prefix + cur.len() + extra);
    for chunk in state.chunks {
        wide.extend(chunk.iter().map(|&byte| u16::from(byte)));
    }
    wide.extend(cur.iter().map(|&byte| u16::from(byte)));
    wide
}

#[cold]
#[inline(never)]
pub(super) fn truncate_chunks(slot: &mut Option<Box<Latin1Chunks>>, cur: &mut Vec<u8>, len: usize) {
    let Some(state) = slot.as_mut() else {
        cur.truncate(len);
        return;
    };
    if len >= state.prefix {
        cur.truncate(len - state.prefix);
        return;
    }
    while let Some(mut chunk) = state.chunks.pop() {
        state.prefix -= chunk.len();
        if len >= state.prefix {
            chunk.truncate(len - state.prefix);
            *cur = chunk;
            if state.chunks.is_empty() {
                *slot = None;
            }
            return;
        }
    }
    cur.clear();
    *slot = None;
}

#[allow(clippy::boxed_local)]
#[cold]
#[inline(never)]
pub(super) fn finish_latin1_chunks(
    strings: &mut StringArena,
    state: Box<Latin1Chunks>,
    cur: Vec<u8>,
    ascii_clean: bool,
) -> StringId {
    let mut ids: SmallVec<[StringId; 32]> = SmallVec::with_capacity(state.chunks.len() + 1);
    for chunk in state.chunks {
        if !chunk.is_empty() {
            let ascii = ascii_clean || chunk.is_ascii();
            ids.push(strings.adopt_latin1_chunk(chunk, ascii));
        }
    }
    if !cur.is_empty() {
        let ascii = ascii_clean || cur.is_ascii();
        ids.push(strings.adopt_latin1_chunk(cur, ascii));
    }
    join_balanced(strings, &ids)
}

fn join_balanced(strings: &mut StringArena, ids: &[StringId]) -> StringId {
    match ids {
        [] => StringId::EMPTY,
        [only] => *only,
        _ => {
            let mid = ids.len() / 2;
            let left = join_balanced(strings, &ids[..mid]);
            let right = join_balanced(strings, &ids[mid..]);
            strings.rope(left, right)
        }
    }
}
