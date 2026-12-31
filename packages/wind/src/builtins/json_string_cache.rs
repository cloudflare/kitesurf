// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size per-parse cache for repeated ASCII string values during `JSON.parse`.
//! Avoids duplicate string cells and buffers without retaining entries across parses.

use alloc::vec;
use alloc::boxed::Box;

use crate::string::{JsStringData, StringArena};
use crate::value::StringId;

const MIN_INPUT_BYTES: usize = 1024;
const MAX_CACHED_LEN: usize = 160;
const TABLE_LEN: usize = 1024;
const TABLE_MASK: usize = TABLE_LEN - 1;
const PROBE_LOOKUPS: u32 = 512;
const MIN_PROBE_HITS: u32 = 32;

pub(super) struct StringCache {
    slots: Box<[StringId; TABLE_LEN]>,
    remaining: u32,
    hits: u32,
}

impl StringCache {
    #[inline]
    fn note_probe(&mut self, hit: bool) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.hits += u32::from(hit);
        self.remaining -= 1;
        self.remaining == 0 && self.hits < MIN_PROBE_HITS
    }
}

/// Lazy per-parse string-value deduplication slot.
/// Tiny documents stay `Off`, and distinct-string inputs drop the table after probing.
pub(super) enum StringCacheSlot {
    Off,
    Ready,
    Active(Box<StringCache>),
}

impl StringCacheSlot {
    pub(super) fn for_input(input_len: usize) -> Self {
        if input_len >= MIN_INPUT_BYTES {
            Self::Ready
        } else {
            Self::Off
        }
    }

    #[inline]
    pub(super) fn intern_ascii(&mut self, strings: &mut StringArena, bytes: &[u8]) -> StringId {
        if matches!(self, Self::Off) || bytes.len() < 2 || bytes.len() > MAX_CACHED_LEN {
            return strings.intern_known_ascii(bytes);
        }
        self.intern_cached(strings, bytes)
    }

    fn intern_cached(&mut self, strings: &mut StringArena, bytes: &[u8]) -> StringId {
        if matches!(self, Self::Ready) {
            *self = match alloc_cache() {
                Some(cache) => Self::Active(cache),
                None => Self::Off,
            };
        }
        let Self::Active(cache) = self else {
            return strings.intern_known_ascii(bytes);
        };
        let idx = (hash_bytes(bytes) as usize) & TABLE_MASK;
        let existing = cache.slots[idx];
        if existing != StringId::EMPTY && ascii_bytes_eq(strings, existing, bytes) {
            if cache.note_probe(true) {
                *self = Self::Off;
            }
            return existing;
        }
        let id = strings.intern_known_ascii(bytes);
        cache.slots[idx] = id;
        if cache.note_probe(false) {
            *self = Self::Off;
        }
        id
    }
}

#[cold]
#[inline(never)]
fn alloc_cache() -> Option<Box<StringCache>> {
    let slots: Box<[StringId; TABLE_LEN]> = vec![StringId::EMPTY; TABLE_LEN]
        .into_boxed_slice()
        .try_into()
        .ok()?;
    Some(Box::new(StringCache {
        slots,
        remaining: PROBE_LOOKUPS,
        hits: 0,
    }))
}

#[inline]
fn ascii_bytes_eq(strings: &StringArena, id: StringId, bytes: &[u8]) -> bool {
    let Some(data) = strings.get(id) else {
        return false;
    };
    if let Some(stored) = data.ascii_bytes() {
        return stored == bytes;
    }
    matches!(data, JsStringData::Latin1 { bytes: stored, .. } if stored.as_ref() == bytes)
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u32 {
    const K: u64 = 0x517C_C1B7_2722_0A95;
    let mut hash = bytes.len() as u64;
    let mut rest = bytes;
    while let Some((chunk, tail)) = rest.split_first_chunk::<8>() {
        let word = u64::from_le_bytes(*chunk);
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(K);
        rest = tail;
    }
    if let Some((chunk, tail)) = rest.split_first_chunk::<4>() {
        let word = u64::from(u32::from_le_bytes(*chunk));
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(K);
        rest = tail;
    }
    for &byte in rest {
        hash = (hash.rotate_left(5) ^ u64::from(byte)).wrapping_mul(K);
    }
    (hash ^ (hash >> 32)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use crate::gc::collect;
    use crate::heap::Heap;
    use crate::host::NoopHostHooks;

    #[test]
    fn cache_shares_ascii_respects_bounds_and_disables_on_misses() {
        let mut strings = StringArena::new();

        let mut small = StringCacheSlot::for_input(MIN_INPUT_BYTES - 1);
        assert!(matches!(small, StringCacheSlot::Off));
        let s1 = small.intern_ascii(&mut strings, b"shared-value");
        let s2 = small.intern_ascii(&mut strings, b"shared-value");
        assert_ne!(s1, s2);

        let mut slot = StringCacheSlot::for_input(MIN_INPUT_BYTES);
        assert!(matches!(slot, StringCacheSlot::Ready));
        assert_eq!(slot.intern_ascii(&mut strings, b""), StringId::EMPTY);
        assert_eq!(
            slot.intern_ascii(&mut strings, b"x"),
            StringId(u32::from(b'x') + 1)
        );
        let too_long = "a".repeat(MAX_CACHED_LEN + 1);
        let l1 = slot.intern_ascii(&mut strings, too_long.as_bytes());
        let l2 = slot.intern_ascii(&mut strings, too_long.as_bytes());
        assert_ne!(l1, l2);
        assert!(matches!(slot, StringCacheSlot::Ready));

        let a1 = slot.intern_ascii(&mut strings, b"click");
        assert!(matches!(slot, StringCacheSlot::Active(_)));
        let a2 = slot.intern_ascii(&mut strings, b"click");
        assert_eq!(a1, a2);

        let edge = "u".repeat(MAX_CACHED_LEN);
        let e1 = slot.intern_ascii(&mut strings, edge.as_bytes());
        let e2 = slot.intern_ascii(&mut strings, edge.as_bytes());
        assert_eq!(e1, e2);

        let mut distinct = StringCacheSlot::for_input(MIN_INPUT_BYTES);
        for i in 0..PROBE_LOOKUPS {
            let text = format!("k{i}");
            let _ = distinct.intern_ascii(&mut strings, text.as_bytes());
        }
        assert!(matches!(distinct, StringCacheSlot::Off));
        let d1 = distinct.intern_ascii(&mut strings, b"repeat-after-off");
        let d2 = distinct.intern_ascii(&mut strings, b"repeat-after-off");
        assert_ne!(d1, d2);

        let mut kept = StringCacheSlot::for_input(MIN_INPUT_BYTES);
        let hot = kept.intern_ascii(&mut strings, b"hot-val");
        for _ in 0..MIN_PROBE_HITS {
            assert_eq!(kept.intern_ascii(&mut strings, b"hot-val"), hot);
        }
        for i in 0..(PROBE_LOOKUPS - MIN_PROBE_HITS - 1) {
            let text = format!("d{i}");
            let _ = kept.intern_ascii(&mut strings, text.as_bytes());
        }
        assert!(matches!(kept, StringCacheSlot::Active(_)));
        let p1 = kept.intern_ascii(&mut strings, b"after-probe");
        let p2 = kept.intern_ascii(&mut strings, b"after-probe");
        assert_eq!(p1, p2);
    }

    #[test]
    fn cache_rejects_collected_and_reused_string_slots() {
        let mut heap = Heap::new();
        let mut cache = StringCacheSlot::for_input(MIN_INPUT_BYTES);
        let first = cache.intern_ascii(&mut heap.strings, b"ephemeral-url");
        assert_eq!(
            cache.intern_ascii(&mut heap.strings, b"ephemeral-url"),
            first
        );
        collect(&mut heap, &[], &mut NoopHostHooks);
        assert!(heap.strings.get(first).is_none());
        let reborn = cache.intern_ascii(&mut heap.strings, b"ephemeral-url");
        assert!(heap.strings.get(reborn).is_some());
        assert_eq!(heap.strings.to_rust_string_lossy(reborn), "ephemeral-url");

        let mut heap2 = Heap::new();
        let mut cache2 = StringCacheSlot::for_input(MIN_INPUT_BYTES);
        let doomed = cache2.intern_ascii(&mut heap2.strings, b"first-val");
        collect(&mut heap2, &[], &mut NoopHostHooks);
        let other = heap2.strings.intern_ascii_str("other-val");
        assert_eq!(other, doomed);
        let fresh = cache2.intern_ascii(&mut heap2.strings, b"first-val");
        assert_ne!(fresh, other);
        assert_eq!(heap2.strings.to_rust_string_lossy(fresh), "first-val");
        assert_eq!(heap2.strings.to_rust_string_lossy(other), "other-val");
    }
}
