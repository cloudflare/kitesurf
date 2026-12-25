// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::{Find, MatchStarts, SIMD_THRESHOLD, Starts, find_byte, find_bytes, find_units};
use crate::heap::Heap;
use crate::string::{SHORT_ASCII, Text};
use crate::value::{StringId, Value};

fn scan<T>(hay: &[T], needle: &[T], limit: usize, find: Find<T>) -> Starts {
    let mut starts = Starts::new();
    let mut from = 0;
    while starts.len() < limit {
        let Some(at) = find(&hay[from..], needle) else {
            break;
        };
        starts.push((from + at) as u32);
        from += at + needle.len();
    }
    starts
}
/// Finds `needle` from left to right, without overlaps and at most `limit` times.
/// An empty needle is found before every unit and at the end, without building a list.
pub(crate) fn match_starts(
    heap: &mut Heap,
    hay: StringId,
    needle: StringId,
    limit: usize,
) -> MatchStarts {
    let hay_len = heap.strings.len(hay);
    let needle_len = heap.strings.len(needle);
    if needle_len == 0 {
        return MatchStarts::positions(hay_len, limit);
    }
    if needle_len > hay_len {
        return MatchStarts::none();
    }
    match heap.strings.read_pair(hay, needle) {
        (Text::Latin1(hay), Text::Latin1(pat)) => match pat.len() {
            1 => MatchStarts::from_starts(scan(hay, pat, limit, find_bytes)),
            _ => MatchStarts::from_starts(super::super::string::search::find_bytes_rare_starts(
                hay, pat, limit,
            )),
        },
        (Text::Latin1(_), Text::Utf16(pat)) if pat.iter().any(|&unit| unit > 0xFF) => {
            MatchStarts::none()
        }
        (hay, pat) => MatchStarts::from_starts(scan(&hay.units(), &pat.units(), limit, find_units)),
    }
}
fn piece(heap: &mut Heap, id: StringId, start: u32, len: u32) -> Value {
    Value::from_string(heap.strings.slice(id, start, len))
}
pub fn split_str(heap: &mut Heap, id: StringId, sep: Option<StringId>, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(separator) = sep else {
        return vec![Value::from_string(id)];
    };
    let (len, step) = (heap.strings.len(id), heap.strings.len(separator));
    if step == 0 {
        let pieces = (len as usize).min(limit) as u32;
        return (0..pieces).map(|at| piece(heap, id, at, 1)).collect();
    }
    let starts = match_starts(heap, id, separator, limit);
    let mut parts = Vec::with_capacity(limit.min(starts.len() + 1));
    let mut from = 0;
    for start in starts {
        parts.push(piece(heap, id, from, start - from));
        from = start + step;
    }
    if parts.len() < limit {
        parts.push(piece(heap, id, from, len - from));
    }
    parts
}

fn count_byte(hay: &[u8], needle: u8, max: usize) -> usize {
    if hay.len() < SIMD_THRESHOLD {
        let mut count = 0;
        for &byte in hay {
            count += usize::from(byte == needle);
        }
        return count.min(max);
    }
    let mut count = 0;
    let mut from = 0;
    while count < max {
        let Some(at) = find_byte(&hay[from..], needle) else {
            break;
        };
        count += 1;
        from += at + 1;
    }
    count
}

#[inline]
fn find_byte_fast(hay: &[u8], needle: u8) -> usize {
    if hay.len() < SIMD_THRESHOLD {
        for (index, &byte) in hay.iter().enumerate() {
            if byte == needle {
                return index;
            }
        }
        return hay.len();
    }
    find_byte(hay, needle).unwrap_or(hay.len())
}

#[inline]
fn push_flat_piece(
    parts: &mut Vec<Value>,
    pending: &mut SmallVec<[(usize, u32, u32); 16]>,
    hay: &[u8],
    start: usize,
    end: usize,
) {
    let len = end - start;
    if len == 0 {
        parts.push(Value::from_string(StringId::EMPTY));
    } else if len == 1 && hay[start] < 128 {
        parts.push(Value::from_string(StringId(u32::from(hay[start]) + 1)));
    } else {
        pending.push((parts.len(), start as u32, len as u32));
        parts.push(Value::UNDEFINED);
    }
}

fn fill_split_pieces(
    heap: &mut Heap,
    id: StringId,
    ascii: bool,
    mut parts: Vec<Value>,
    pending: &[(usize, u32, u32)],
) -> Vec<Value> {
    if pending.is_empty() {
        return parts;
    }
    for &(slot, start, len) in pending {
        let piece = if ascii && (len as usize) <= SHORT_ASCII {
            let mut buf = [0u8; SHORT_ASCII];
            if let Some(Text::Latin1(hay)) = heap.strings.text(id) {
                let range = start as usize..(start + len) as usize;
                buf[..len as usize].copy_from_slice(&hay[range]);
            }
            heap.strings.alloc_short_ascii(buf, len as u8)
        } else {
            heap.strings.slice(id, start, len)
        };
        parts[slot] = Value::from_string(piece);
    }
    parts
}

/// Splits flat Latin-1 `id` on one byte into an exact-sized `Vec<Value>` without `match_starts`.
/// Empty and single ASCII pieces use static ids; short ASCII copies inline and longer views slice.
pub fn split_flat_byte(heap: &mut Heap, id: StringId, needle: u8, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let mut pending: SmallVec<[(usize, u32, u32); 16]> = SmallVec::new();
    let (parts, ascii) = {
        let Some(Text::Latin1(hay)) = heap.strings.text(id) else {
            return Vec::new();
        };
        let ascii = heap.strings.is_ascii(id);
        let total = count_byte(hay, needle, limit - 1) + 1;
        let mut parts = Vec::with_capacity(total);
        let mut start = 0usize;
        while parts.len() + 1 < total {
            let end = start + find_byte_fast(&hay[start..], needle);
            push_flat_piece(&mut parts, &mut pending, hay, start, end);
            start = end + 1;
        }
        let tail_end = if total == limit {
            start + find_byte_fast(&hay[start..], needle)
        } else {
            hay.len()
        };
        push_flat_piece(&mut parts, &mut pending, hay, start, tail_end);
        (parts, ascii)
    };
    fill_split_pieces(heap, id, ascii, parts, &pending)
}
