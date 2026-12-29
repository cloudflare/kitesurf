// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;

use super::{Find, MatchStarts, SIMD_THRESHOLD, Starts, find_byte, find_bytes, find_units};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::string::{SHORT_ASCII, Text};
use crate::value::{StringId, Value};

#[optimize(size)]
pub(crate) fn array_limit_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid array length")
}

/// Fallible array builder enforcing its caller limit.
pub(crate) struct BudgetedArrayBuilder<T = Value> {
    items: Vec<T>,
    limit: usize,
}

impl<T> BudgetedArrayBuilder<T> {
    pub(crate) fn with_capacity(hint: usize, limit: usize) -> Result<Self, JsError> {
        Ok(Self {
            items: Vec::with_capacity(hint.min(limit)),
            limit,
        })
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, value: T) -> Result<(), JsError> {
        if self.items.len() >= self.limit {
            return Err(array_limit_error());
        }
        self.items.push(value);
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn into_vec(self) -> Vec<T> {
        self.items
    }
}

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

#[cfg(test)]
pub(crate) fn try_match_starts(
    heap: &mut Heap,
    hay: StringId,
    needle: StringId,
    limit: usize,
) -> Result<MatchStarts, JsError> {
    Ok(match_starts(heap, hay, needle, limit))
}

#[cfg(test)]
pub(crate) fn try_split_str(
    heap: &mut Heap,
    id: StringId,
    sep: Option<StringId>,
    limit: usize,
) -> Result<Vec<Value>, JsError> {
    Ok(split_str(heap, id, sep, limit))
}

#[cfg(test)]
pub(crate) fn try_split_flat_byte(
    heap: &mut Heap,
    id: StringId,
    needle: u8,
    limit: usize,
) -> Result<Vec<Value>, JsError> {
    Ok(split_flat_byte(heap, id, needle, limit))
}

const SHORT_CACHE_MAX: u8 = 7;

enum SplitPiece {
    Static(StringId),
    Short([u8; SHORT_ASCII], u8),
    Slice(u32, u32),
}

#[inline(always)]
fn stage_flat_piece(
    staged: &mut Vec<SplitPiece>,
    hay: &[u8],
    ascii: bool,
    start: usize,
    end: usize,
) {
    let len = end - start;
    if len == 0 {
        staged.push(SplitPiece::Static(StringId::EMPTY));
    } else if len == 1 && hay[start] < 128 {
        staged.push(SplitPiece::Static(StringId(u32::from(hay[start]) + 1)));
    } else if ascii && len <= SHORT_ASCII {
        let mut buf = [0u8; SHORT_ASCII];
        for (dst, &byte) in buf.iter_mut().zip(hay[start..end].iter()) {
            *dst = byte;
        }
        staged.push(SplitPiece::Short(buf, len as u8));
    } else {
        staged.push(SplitPiece::Slice(start as u32, len as u32));
    }
}

#[inline(always)]
fn scan_flat_byte(
    hay: &[u8],
    ascii: bool,
    needle: u8,
    limit: usize,
    staged: &mut Vec<SplitPiece>,
) -> bool {
    let mut start = 0usize;
    if hay.len() >= SIMD_THRESHOLD {
        while staged.len() < limit {
            let Some(rel) = find_byte(&hay[start..], needle) else {
                break;
            };
            let end = start + rel;
            stage_flat_piece(staged, hay, ascii, start, end);
            start = end + 1;
        }
    } else {
        let mut pos = 0usize;
        while pos < hay.len() {
            if hay[pos] == needle {
                stage_flat_piece(staged, hay, ascii, start, pos);
                start = pos + 1;
                if staged.len() == limit {
                    break;
                }
            }
            pos += 1;
        }
    }
    if staged.len() >= limit {
        return false;
    }
    if staged.is_empty() {
        return true;
    }
    stage_flat_piece(staged, hay, ascii, start, hay.len());
    false
}

/// Splits flat Latin-1 `id` on one byte in a single pass without re-reading `text(id)`.
/// Static ASCII, inline short ASCII, and slice bounds are staged before allocating strings.
pub fn split_flat_byte(heap: &mut Heap, id: StringId, needle: u8, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let mut staged: Vec<SplitPiece> = Vec::new();
    let single = {
        let Some(Text::Latin1(hay)) = heap.strings.text(id) else {
            return Vec::new();
        };
        scan_flat_byte(hay, heap.strings.is_ascii(id), needle, limit, &mut staged)
    };
    if single {
        return vec![Value::from_string(id)];
    }
    let mut parts = Vec::with_capacity(staged.len());
    for piece in staged {
        let part = match piece {
            SplitPiece::Static(static_id) => static_id,
            SplitPiece::Short(buf, len) => {
                if len <= SHORT_CACHE_MAX {
                    let key = u64::from_le_bytes([
                        len, buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6],
                    ]);
                    heap.strings.intern_short_key(key)
                } else {
                    heap.strings.alloc_short_ascii(buf, len)
                }
            }
            SplitPiece::Slice(start, len) => heap.strings.slice(id, start, len),
        };
        parts.push(Value::from_string(part));
    }
    parts
}
