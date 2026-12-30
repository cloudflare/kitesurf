// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! List-backed compiler indexes that spill to hashing above a small size.

use alloc::vec::Vec;
#[cfg(test)]
use std::thread_local;

use smallvec::SmallVec;

use crate::small_map::SmallMap;

/// Entries kept on the linear list before a hash index is built.
const SMALL_COLLECTION_LIMIT: usize = 16;

#[derive(Default)]
pub(crate) struct UpvalueCache {
    list: SmallVec<[(u32, u16); 8]>,
    index: Option<SmallMap<u32, u16>>,
}

impl UpvalueCache {
    pub(crate) fn get(&self, id: u32) -> Option<u16> {
        if let Some(index) = &self.index {
            #[cfg(test)]
            bump_upvalue_cache_probes(1);
            return index.get(&id).copied();
        }
        let mut found = None;
        for &(key, value) in &self.list {
            #[cfg(test)]
            bump_upvalue_cache_probes(1);
            if key == id {
                found = Some(value);
                break;
            }
        }
        found
    }

    pub(crate) fn insert(&mut self, id: u32, value: u16) {
        if let Some(index) = &mut self.index {
            index.insert(id, value);
            return;
        }
        self.list.push((id, value));
        if self.list.len() > SMALL_COLLECTION_LIMIT {
            self.promote();
        }
    }

    pub(crate) fn entry_or_insert(&mut self, id: u32, value: u16) {
        if self.get(id).is_none() {
            self.insert(id, value);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.list.clear();
        self.index = None;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.list.is_empty() && self.index.is_none()
    }

    pub(crate) fn from_pairs(pairs: Vec<(u32, u16)>) -> Self {
        let mut cache = UpvalueCache::default();
        for (id, value) in pairs {
            cache.insert(id, value);
        }
        cache
    }

    #[cold]
    fn promote(&mut self) {
        let mut index = SmallMap::default();
        for &(id, value) in &self.list {
            index.entry(id).or_insert(value);
        }
        self.list = SmallVec::new();
        self.index = Some(index);
    }
}

#[cfg(test)]
thread_local! {
    static UPVALUE_CACHE_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CAPTURE_BINDING_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn bump_upvalue_cache_probes(amount: u64) {
    UPVALUE_CACHE_PROBES.with(|cell| cell.set(cell.get() + amount));
}

#[cfg(test)]
pub(crate) fn bump_capture_binding_probes() {
    CAPTURE_BINDING_PROBES.with(|cell| cell.set(cell.get() + 1));
}

#[cfg(test)]
pub(crate) fn reset_upvalue_cache_probes() {
    UPVALUE_CACHE_PROBES.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn upvalue_cache_probes() -> u64 {
    UPVALUE_CACHE_PROBES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_capture_binding_probes() {
    CAPTURE_BINDING_PROBES.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn capture_binding_probes() -> u64 {
    CAPTURE_BINDING_PROBES.with(std::cell::Cell::get)
}
