// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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

}

    staged: &mut Vec<SplitPiece>,
    hay: &[u8],
    start: usize,
    end: usize,
) {
    let len = end - start;
    if len == 0 {
    } else if len == 1 && hay[start] < 128 {
    } else {
    }
}

    ascii: bool,
    staged: &mut Vec<SplitPiece>,
            }
    }
}

pub fn split_flat_byte(heap: &mut Heap, id: StringId, needle: u8, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let mut staged: Vec<SplitPiece> = Vec::new();
        let Some(Text::Latin1(hay)) = heap.strings.text(id) else {
            return Vec::new();
        };
    };
}
