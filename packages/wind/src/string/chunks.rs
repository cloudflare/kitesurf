// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold helpers for chunked Latin-1 `TextBuilder` storage above `CHUNK_BYTES`.
//! Keeping completed chunks behind an optional box preserves the two-variant `Units` fast path.

use smallvec::SmallVec;

use super::super::StringKind;
use super::super::ascii::{AsciiText, SHORT};
use super::CHUNK_BYTES;
use super::{SHORT_TEMPLATE, TextBuilder};
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::string::StringArena;
use crate::value::{StringId, Value};

const HIGH_BITS_MASK: u64 = 0x8080_8080_8080_8080;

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
pub(super) fn copy_slice_no_bulk(mut dst: &mut [u8], mut src: &[u8]) -> bool {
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
pub(super) fn copy_up_to_8(mut dst: &mut [u8], mut src: &[u8]) -> bool {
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

pub(super) fn push_tiny_i32<const N: usize>(
    out: &mut [u8; N],
    len: &mut usize,
    value: i32,
) -> bool {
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
pub(crate) fn latin1_kind(bytes: Vec<u8>) -> StringKind {
    if bytes.len() <= SHORT {
        return match AsciiText::short(&bytes) {
            Some(text) => StringKind::Ascii(text),
            None => StringKind::Latin1(bytes.into_boxed_slice()),
        };
    }
    if !bytes.is_ascii() {
        return StringKind::Latin1(bytes.into_boxed_slice());
    }
    match String::from_utf8(bytes) {
        Ok(text) => StringKind::Ascii(AsciiText::from_long_str(text)),
        Err(error) => StringKind::Latin1(error.into_bytes().into_boxed_slice()),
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
) -> bool {
    let ascii = bytes.is_ascii();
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
        return ascii;
    }
    push_latin1_chunked(slot, out, bytes);
    ascii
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

#[allow(clippy::boxed_local)]
#[optimize(size)]
#[cold]
#[inline(never)]
pub(super) fn chunks_to_lossy_string(state: Box<Latin1Chunks>, cur: Vec<u8>) -> String {
    let mut out = String::with_capacity(state.prefix + cur.len());
    for chunk in state.chunks {
        out.extend(chunk.iter().map(|&byte| char::from(byte)));
    }
    out.extend(cur.iter().map(|&byte| char::from(byte)));
    out
}
