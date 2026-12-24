// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact single-threaded string interner shared across CSS parsing and DOM traits.

use rustc_hash::FxHashMap;

/// Interned identifier index into an AtomTable. Zero is the empty string.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AtomId(pub u32);

impl AtomId {
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Per-document single-threaded string interner.
#[derive(Clone, Debug)]
pub struct AtomTable {
    strings: Vec<String>,
    lookup: FxHashMap<String, AtomId>,
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomTable {
    /// Create a table with AtomId::EMPTY reserved at index 0.
    pub fn new() -> Self {
        let mut lookup = FxHashMap::default();
        lookup.insert(String::new(), AtomId::EMPTY);
        Self {
            strings: vec![String::new()],
            lookup,
        }
    }

    /// Intern an exact string, returning its stable AtomId.
    pub fn intern(&mut self, value: &str) -> AtomId {
        if let Some(&id) = self.lookup.get(value) {
            return id;
        }
        let id = AtomId(self.strings.len() as u32);
        let owned = value.to_owned();
        self.lookup.insert(owned.clone(), id);
        self.strings.push(owned);
        id
    }

    /// Intern an ASCII-lowercased string without allocating if already lowercase and interned.
    pub fn intern_ascii_lowercase(&mut self, value: &str) -> AtomId {
        if !value.bytes().any(|b| b.is_ascii_uppercase()) {
            return self.intern(value);
        }
        let lower = value.to_ascii_lowercase();
        self.intern(&lower)
    }

    /// Look up an already-interned string without mutating the table.
    #[inline]
    pub fn get(&self, value: &str) -> Option<AtomId> {
        self.lookup.get(value).copied()
    }

    /// Resolve an AtomId back to its string slice.
    #[inline]
    pub fn resolve(&self, id: AtomId) -> &str {
        self.strings.get(id.0 as usize).map_or("", String::as_str)
    }

    /// Number of interned entries including the empty atom at 0.
    #[inline]
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.strings.len() <= 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_dedups_and_lowercases() {
        let mut table = AtomTable::new();
        assert_eq!(table.resolve(AtomId::EMPTY), "");
        let a = table.intern("div");
        let b = table.intern_ascii_lowercase("DIV");
        assert_eq!(a, b);
        assert_eq!(table.resolve(a), "div");
        assert_eq!(table.get("div"), Some(a));
        assert_eq!(table.get("span"), None);
    }
}
