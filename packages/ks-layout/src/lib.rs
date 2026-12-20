// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Logical geometry and layout cache scaffolding for the Kitesurf engine.

pub mod geometry;

use std::mem::size_of;
use std::num::NonZeroU32;

const _: () = assert!(size_of::<BoxId>() == 4);
const _: () = assert!(size_of::<Option<BoxId>>() == 4);
const _: () = assert!(size_of::<FragmentId>() == 4);
const _: () = assert!(size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(size_of::<LayoutCacheEntry>() <= 56);

/// Identifier of a layout box.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BoxId(NonZeroU32);

impl BoxId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Identifier of a layout fragment.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FragmentId(NonZeroU32);

impl FragmentId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Cached layout result for a box under one constraint hash.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutCacheEntry {
    pub constraint_hash: u64,
    pub width: f32,
    pub height: f32,
    pub content_width: f32,
    pub content_height: f32,
    pub first_baseline: f32,
    pub last_baseline: f32,
    pub min_content: f32,
    pub max_content: f32,
    pub flags: u32,
    pub rare_idx: Option<NonZeroU32>,
}

/// Layout engine stub.
#[derive(Clone, Debug, Default)]
pub struct LayoutEngine;

impl LayoutEngine {
    /// Create a layout engine.
    pub fn new() -> Self {
        Self
    }

    /// Release transient layout scratch storage.
    pub fn release_scratch(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::{BoxId, FragmentId, LayoutCacheEntry};
    use std::mem::size_of;

    #[test]
    fn size_budgets_hold() {
        assert_eq!(size_of::<BoxId>(), 4);
        assert_eq!(size_of::<Option<BoxId>>(), 4);
        assert_eq!(size_of::<FragmentId>(), 4);
        assert_eq!(size_of::<Option<FragmentId>>(), 4);
        assert!(size_of::<LayoutCacheEntry>() <= 56);
    }

    #[test]
    fn layout_ids_round_trip_indices() {
        let box_id = BoxId::from_index(0).expect("zero index maps to a box id");
        assert_eq!(box_id.index(), 0);
        assert_eq!(box_id.raw(), 1);
        let fragment_id = FragmentId::from_index(9).expect("index maps to a fragment id");
        assert_eq!(fragment_id.index(), 9);
        assert_eq!(fragment_id.raw(), 10);
        assert!(BoxId::from_index(u32::MAX).is_none());
        assert!(FragmentId::from_index(u32::MAX).is_none());
    }

    #[test]
    fn layout_cache_entry_defaults_are_zeroed() {
        let entry = LayoutCacheEntry::default();
        assert_eq!(entry.constraint_hash, 0);
        assert_eq!(entry.rare_idx, None);
        assert_eq!(entry.flags, 0);
    }
}
