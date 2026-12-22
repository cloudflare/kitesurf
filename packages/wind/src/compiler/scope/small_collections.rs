// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! List-backed compiler indexes that spill to hashing above a small size.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;

/// Entries kept on the linear list before a hash index is built.
const SMALL_COLLECTION_LIMIT: usize = 16;

#[derive(Default)]
pub(crate) struct UpvalueCache {
    list: Vec<(u32, u16)>,
    index: Option<FxHashMap<u32, u16>>,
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

    pub(crate) fn pairs(&self) -> Vec<(u32, u16)> {
        if let Some(index) = &self.index {
            let mut out: Vec<(u32, u16)> = index.iter().map(|(&id, &slot)| (id, slot)).collect();
            out.sort_unstable();
            out
        } else {
            self.list.clone()
        }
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
        let mut index = FxHashMap::default();
        index.reserve(self.list.len() * 2);
        for &(id, value) in &self.list {
            index.entry(id).or_insert(value);
        }
        self.list = Vec::new();
        self.index = Some(index);
    }
}

#[derive(Default)]
pub(crate) struct AtomSet {
    list: SmallVec<[Atom; 8]>,
    set: Option<FxHashSet<Atom>>,
}

impl AtomSet {
    pub(crate) fn contains(&self, atom: Atom) -> bool {
        if let Some(set) = &self.set {
            #[cfg(test)]
            bump_unresolved_name_probes(1);
            return set.contains(&atom);
        }
        self.list_contains(atom)
    }

    pub(crate) fn insert(&mut self, atom: Atom) {
        if let Some(set) = &mut self.set {
            #[cfg(test)]
            bump_unresolved_name_probes(1);
            set.insert(atom);
            return;
        }
        if self.list_contains(atom) {
            return;
        }
        self.list.push(atom);
        if self.list.len() > SMALL_COLLECTION_LIMIT {
            self.promote();
        }
    }

    fn list_contains(&self, atom: Atom) -> bool {
        for &entry in &self.list {
            #[cfg(test)]
            bump_unresolved_name_probes(1);
            if entry == atom {
                return true;
            }
        }
        false
    }

    #[cold]
    fn promote(&mut self) {
        let mut set = FxHashSet::default();
        set.reserve(self.list.len() * 2);
        for atom in self.list.drain(..) {
            set.insert(atom);
        }
        self.set = Some(set);
    }
}

#[cfg(test)]
thread_local! {
    static UPVALUE_CACHE_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CAPTURE_BINDING_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static UNRESOLVED_NAME_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn bump_upvalue_cache_probes(amount: u64) {
    UPVALUE_CACHE_PROBES.with(|cell| cell.set(cell.get() + amount));
}

#[cfg(test)]
fn bump_unresolved_name_probes(amount: u64) {
    UNRESOLVED_NAME_PROBES.with(|cell| cell.set(cell.get() + amount));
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

#[cfg(test)]
pub(crate) fn reset_unresolved_name_probes() {
    UNRESOLVED_NAME_PROBES.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn unresolved_name_probes() -> u64 {
    UNRESOLVED_NAME_PROBES.with(std::cell::Cell::get)
}
