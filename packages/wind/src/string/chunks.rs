// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold helpers for chunked Latin-1 `TextBuilder` storage above `CHUNK_BYTES`.
//! Keeping completed chunks behind an optional box preserves the two-variant `Units` fast path.

use smallvec::SmallVec;

use super::CHUNK_BYTES;
use crate::string::StringArena;
use crate::value::StringId;

pub(super) struct Latin1Chunks {
    pub(super) chunks: Vec<Vec<u8>>,
    pub(super) prefix: usize,
}

#[cold]
#[inline(never)]
fn flush_latin1_chunk(slot: &mut Option<Box<Latin1Chunks>>, out: &mut SmallVec<[u8; 64]>) {
    let fresh = SmallVec::from_vec(Vec::with_capacity(CHUNK_BYTES));
    let done = core::mem::replace(out, fresh).into_vec();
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
pub(super) fn push_byte_grow(
    slot: &mut Option<Box<Latin1Chunks>>,
    out: &mut SmallVec<[u8; 64]>,
    byte: u8,
) {
    if out.len() >= CHUNK_BYTES {
        flush_latin1_chunk(slot, out);
    }
    out.push(byte);
}

#[cold]
#[inline(never)]
pub(super) fn push_latin1_grow(
    slot: &mut Option<Box<Latin1Chunks>>,
    out: &mut SmallVec<[u8; 64]>,
    bytes: &[u8],
) {
    if out.len().saturating_add(bytes.len()) <= CHUNK_BYTES {
        out.extend_from_slice(bytes);
        return;
    }
    push_latin1_chunked(slot, out, bytes);
}

#[cold]
#[inline(never)]
fn push_latin1_chunked(
    slot: &mut Option<Box<Latin1Chunks>>,
    out: &mut SmallVec<[u8; 64]>,
    mut bytes: &[u8],
) {
    while !bytes.is_empty() {
        let limit = out.capacity().max(CHUNK_BYTES);
        let room = limit.saturating_sub(out.len()).min(bytes.len());
        if room > 0 {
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
pub(super) fn flatten_latin1(state: Box<Latin1Chunks>, cur: &mut SmallVec<[u8; 64]>) {
    let mut flat = Vec::with_capacity(state.prefix + cur.len());
    for chunk in state.chunks {
        flat.extend_from_slice(&chunk);
    }
    flat.extend_from_slice(cur);
    *cur = SmallVec::from_vec(flat);
}

#[allow(clippy::boxed_local)]
#[cold]
#[inline(never)]
pub(super) fn widen_latin1_chunks(
    state: Box<Latin1Chunks>,
    cur: SmallVec<[u8; 64]>,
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
pub(super) fn truncate_chunks(
    slot: &mut Option<Box<Latin1Chunks>>,
    cur: &mut SmallVec<[u8; 64]>,
    len: usize,
) {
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
            *cur = SmallVec::from_vec(chunk);
            if state.chunks.is_empty() {
                *slot = None;
            }
            return;
        }
    }
    cur.clear();
    *slot = None;
}

fn adopt_chunk(strings: &mut StringArena, chunk: Vec<u8>, ascii: bool) -> StringId {
    if ascii {
        if chunk.len() > super::SHORT {
            strings.adopt_ascii(chunk)
        } else {
            strings.intern_ascii(&chunk)
        }
    } else {
        strings.adopt_latin1(chunk)
    }
}

#[allow(clippy::boxed_local)]
#[cold]
#[inline(never)]
pub(super) fn finish_latin1_chunks(
    strings: &mut StringArena,
    state: Box<Latin1Chunks>,
    cur: SmallVec<[u8; 64]>,
    ascii: bool,
) -> StringId {
    let mut ids: SmallVec<[StringId; 32]> = SmallVec::with_capacity(state.chunks.len() + 1);
    for chunk in state.chunks {
        if !chunk.is_empty() {
            ids.push(adopt_chunk(strings, chunk, ascii));
        }
    }
    if !cur.is_empty() {
        let tail = if cur.spilled() {
            adopt_chunk(strings, cur.into_vec(), ascii)
        } else if ascii {
            strings.intern_ascii(&cur)
        } else {
            strings.intern_latin1(&cur)
        };
        ids.push(tail);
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
pub(super) fn chunks_to_lossy_string(state: Box<Latin1Chunks>, cur: SmallVec<[u8; 64]>) -> String {
    let mut out = String::with_capacity(state.prefix + cur.len());
    for chunk in state.chunks {
        out.extend(chunk.iter().map(|&byte| char::from(byte)));
    }
    out.extend(cur.iter().map(|&byte| char::from(byte)));
    out
}
