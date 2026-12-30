// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct-mapped `(shape, StringId) -> slot offset` cache packed into one `u64` per entry.
//! Owned by `StringArena` and cleared whenever strings are swept so reused ids never hit.

use alloc::boxed::Box;

use crate::value::{ShapeId, StringId};

const TEXT_PLACE_BITS: u32 = 8;
const TEXT_PLACES: usize = 1 << TEXT_PLACE_BITS;
const TEXT_PLACE_MASK: usize = TEXT_PLACES - 1;
pub(crate) const MAX_CACHED_SHAPE: u32 = 1 << 24;
const MAX_CACHED_TEXT: u32 = 1 << 28;
const MAX_CACHED_OFFSET: u16 = 1 << 12;
pub(crate) const MISSING_OFFSET: u16 = MAX_CACHED_OFFSET - 1;
const _: () = assert!(crate::shape::MAX_NAMED_SHAPE_PROPS < MISSING_OFFSET);
const KEY_MASK: u64 = (1u64 << 52) - 1;

struct TextPlaceCache {
    entries: [u64; TEXT_PLACES],
    dirty: bool,
    missing_guard: u64,
}

const _: () = assert!(core::mem::size_of::<TextPlaceCache>() <= 4096);

impl TextPlaceCache {
    const fn empty() -> Self {
        Self {
            entries: [0; TEXT_PLACES],
            dirty: false,
            missing_guard: 0,
        }
    }
}

impl core::fmt::Debug for TextPlaceCache {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TextPlaceCache")
            .field("dirty", &self.dirty)
            .finish()
    }
}

/// Owns the pre-allocated text-place table on `StringArena` while keeping swap slots empty.
/// Cloned realms get a fresh empty table so snapshot entries never leak across realms.
#[derive(Debug)]
pub(crate) struct TextPlaceSlot(Option<Box<TextPlaceCache>>);

impl Default for TextPlaceSlot {
    fn default() -> Self {
        Self::allocated()
    }
}

impl Clone for TextPlaceSlot {
    fn clone(&self) -> Self {
        if self.0.is_some() {
            Self::allocated()
        } else {
            Self::empty()
        }
    }
}

impl TextPlaceSlot {
    pub(crate) fn allocated() -> Self {
        Self(Some(Box::new(TextPlaceCache::empty())))
    }

    pub(crate) const fn empty() -> Self {
        Self(None)
    }

    #[inline(always)]
    const fn slot(shape: ShapeId, text: StringId) -> usize {
        (((shape.0 << 4) ^ (shape.0 >> 4)) ^ text.0) as usize & TEXT_PLACE_MASK
    }

    #[inline(always)]
    pub(crate) fn find(&self, shape: ShapeId, text: StringId) -> Option<u16> {
        debug_assert!(shape.is_dynamic() && shape.0 < MAX_CACHED_SHAPE);
        let cache = self.0.as_deref()?;
        let entry = cache.entries[Self::slot(shape, text)];
        let want = u64::from(shape.0) | (u64::from(text.0) << 24);
        if (entry & KEY_MASK) == want {
            Some((entry >> 52) as u16)
        } else {
            None
        }
    }

    #[inline(never)]
    pub(crate) fn insert(&mut self, shape: ShapeId, text: StringId, offset: u16) {
        if !shape.is_dynamic()
            || shape.0 >= MAX_CACHED_SHAPE
            || text.0 >= MAX_CACHED_TEXT
            || offset >= MISSING_OFFSET
        {
            return;
        }
        let Some(cache) = self.0.as_deref_mut() else {
            return;
        };
        let packed = u64::from(shape.0) | (u64::from(text.0) << 24) | (u64::from(offset) << 52);
        cache.entries[Self::slot(shape, text)] = packed;
        cache.dirty = true;
    }

    #[inline(always)]
    pub(crate) fn missing_valid(&self, proto_raw: u32, proto_epoch: u32) -> bool {
        let Some(cache) = self.0.as_deref() else {
            return false;
        };
        proto_raw != 0
            && cache.missing_guard == ((u64::from(proto_raw) << 32) | u64::from(proto_epoch))
    }

    /// Caches an absent text key for `(shape, text)` guarded by `(proto_raw, proto_epoch)`.
    /// Clears prior entries if the guard changes so stale negative entries can never match.
    #[inline(never)]
    pub(crate) fn insert_missing(
        &mut self,
        shape: ShapeId,
        text: StringId,
        proto_raw: u32,
        proto_epoch: u32,
    ) {
        if !shape.is_dynamic()
            || shape.0 >= MAX_CACHED_SHAPE
            || text.0 >= MAX_CACHED_TEXT
            || proto_raw == 0
        {
            return;
        }
        let Some(cache) = self.0.as_deref_mut() else {
            return;
        };
        let guard = (u64::from(proto_raw) << 32) | u64::from(proto_epoch);
        if cache.missing_guard != 0 && cache.missing_guard != guard {
            cache.entries.fill(0);
        }
        cache.missing_guard = guard;
        let packed =
            u64::from(shape.0) | (u64::from(text.0) << 24) | (u64::from(MISSING_OFFSET) << 52);
        cache.entries[Self::slot(shape, text)] = packed;
        cache.dirty = true;
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        if let Some(cache) = self.0.as_deref_mut()
            && cache.dirty
        {
            cache.entries.fill(0);
            cache.missing_guard = 0;
            cache.dirty = false;
        }
    }
}
