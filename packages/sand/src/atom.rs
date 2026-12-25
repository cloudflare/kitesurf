// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact single-threaded string interner shared across CSS parsing and DOM traits.

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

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

#[inline]
fn hash_str(value: &str) -> u32 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish() as u32
}

const STACK_LOWER_LEN: usize = 64;

/// Apply ASCII lowercasing to `value`, using a stack buffer for short strings.
fn with_ascii_lower<R>(value: &str, visit: impl FnOnce(&str) -> R) -> R {
    if !value.bytes().any(|b| b.is_ascii_uppercase()) {
        return visit(value);
    }
    let bytes = value.as_bytes();
    if bytes.len() > STACK_LOWER_LEN {
        return visit(&value.to_ascii_lowercase());
    }
    let mut buffer = [0u8; STACK_LOWER_LEN];
    let Some(buf) = buffer.get_mut(..bytes.len()) else {
        return visit(value);
    };
    for (slot, byte) in buf.iter_mut().zip(bytes) {
        *slot = byte.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(buf).unwrap_or(value);
    visit(lower)
}

fn table_capacity(count: usize) -> usize {
    let mut cap = 4usize;
    while cap * 7 < count * 10 {
        cap *= 2;
    }
    cap
}

/// Per-document single-threaded string interner backed by one UTF-8 slab.
#[derive(Clone, Debug)]
pub struct AtomTable {
    buf: String,
    offsets: Vec<u32>,
    slots: Vec<(u32, u32)>,
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomTable {
    /// Create a table with AtomId::EMPTY reserved at index 0.
    pub fn new() -> Self {
        let mut table = Self {
            buf: String::new(),
            offsets: vec![0, 0],
            slots: Vec::new(),
        };
        table.fill_slots(4);
        table
    }

    /// Create a table pre-sized for `strings` entries totaling `bytes` UTF-8 bytes.
    pub fn with_capacity(strings: usize, bytes: usize) -> Self {
        let mut offsets = Vec::with_capacity(strings.saturating_add(1));
        offsets.extend_from_slice(&[0, 0]);
        let count = strings.saturating_add(1);
        Self {
            buf: String::with_capacity(bytes),
            offsets,
            slots: vec![(0u32, 0u32); table_capacity(count)],
        }
    }

    /// Intern an exact string, returning its stable AtomId.
    pub fn intern(&mut self, value: &str) -> AtomId {
        if self.slots.is_empty() {
            self.fill_slots(table_capacity(self.count()));
        }
        let hash = hash_str(value);
        let found = self
            .find_slot(hash, value)
            .and_then(|pos| self.slots.get(pos));
        if let Some(&(_, stored)) = found {
            return AtomId(stored.saturating_sub(1));
        }
        let id = AtomId(self.count() as u32);
        self.buf.push_str(value);
        self.offsets.push(self.buf.len() as u32);
        if self.count() * 10 > self.slots.len() * 7 {
            self.fill_slots(self.slots.len() * 2);
        } else {
            Self::place(&mut self.slots, hash, id.0 + 1);
        }
        id
    }

    /// Intern an ASCII-lowercased string without allocating for short uppercase input.
    pub fn intern_ascii_lowercase(&mut self, value: &str) -> AtomId {
        with_ascii_lower(value, |lower| self.intern(lower))
    }

    /// Look up an ASCII-lowercased string without mutating the table or allocating.
    #[inline]
    pub fn get_ascii_lower(&self, value: &str) -> Option<AtomId> {
        with_ascii_lower(value, |lower| self.get(lower))
    }

    /// Look up an already-interned string without mutating the table.
    #[inline]
    pub fn get(&self, value: &str) -> Option<AtomId> {
        if self.slots.is_empty() {
            return (0..self.count())
                .find(|&index| self.entry(index) == value)
                .map(|index| AtomId(index as u32));
        }
        let hash = hash_str(value);
        let pos = self.find_slot(hash, value)?;
        let (_, stored) = *self.slots.get(pos)?;
        Some(AtomId(stored.saturating_sub(1)))
    }

    /// Look up an interned string by its UTF-8 bytes without requiring a `str`.
    #[inline]
    pub fn get_bytes(&self, value: &[u8]) -> Option<AtomId> {
        self.get(std::str::from_utf8(value).ok()?)
    }

    /// Resolve an AtomId back to its string slice.
    #[inline]
    pub fn resolve(&self, id: AtomId) -> &str {
        let index = id.0 as usize;
        if index >= self.count() {
            return "";
        }
        self.entry(index)
    }

    /// Number of interned entries including the empty atom at 0.
    #[inline]
    pub fn len(&self) -> usize {
        self.count()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() <= 1
    }

    /// Drop the hash index; get scans linearly and intern rebuilds it lazily.
    pub fn release_lookup(&mut self) {
        self.slots = Vec::new();
    }

    fn count(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    fn entry(&self, index: usize) -> &str {
        let Some(&start) = self.offsets.get(index) else {
            return "";
        };
        let Some(&end) = self.offsets.get(index + 1) else {
            return "";
        };
        self.buf.get(start as usize..end as usize).unwrap_or("")
    }

    fn place(slots: &mut [(u32, u32)], hash: u32, stored: u32) {
        let Some(mask) = slots.len().checked_sub(1) else {
            return;
        };
        let mut pos = hash as usize & mask;
        while slots.get(pos).is_some_and(|&(_, s)| s != 0) {
            pos = (pos + 1) & mask;
        }
        if let Some(slot) = slots.get_mut(pos) {
            *slot = (hash, stored);
        }
    }

    #[inline]
    fn find_slot(&self, hash: u32, value: &str) -> Option<usize> {
        let mask = self.slots.len().checked_sub(1)?;
        let mut pos = hash as usize & mask;
        loop {
            let (slot_hash, stored) = *self.slots.get(pos)?;
            if stored == 0 {
                return None;
            }
            if slot_hash == hash && self.resolve(AtomId(stored - 1)) == value {
                return Some(pos);
            }
            pos = (pos + 1) & mask;
        }
    }

    #[cold]
    #[inline(never)]
    fn fill_slots(&mut self, cap: usize) {
        let mut slots = vec![(0u32, 0u32); cap];
        for index in 0..self.count() {
            let hash = hash_str(self.entry(index));
            Self::place(&mut slots, hash, index as u32 + 1);
        }
        self.slots = slots;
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

    #[test]
    fn slab_stores_entries_contiguously() {
        let mut table = AtomTable::new();
        let values = ["div", "héllo", "世界", ""];
        for value in values {
            let id = table.intern(value);
            assert_eq!(table.resolve(id), value);
        }
        assert_eq!(table.offsets.len(), table.len() + 1);
        assert_eq!(table.offsets[0], 0);
        let total: usize = values.iter().map(|v| v.len()).sum();
        assert_eq!(table.buf.len(), total);
        assert_eq!(table.offsets[table.len()], total as u32);
    }

    #[test]
    fn grows_across_many_atoms() {
        let mut table = AtomTable::new();
        let mut ids = Vec::new();
        for i in 0..200 {
            let text = format!("atom-{i}");
            let id = table.intern(&text);
            assert_eq!(table.resolve(id), text);
            assert_eq!(table.get(&text), Some(id));
            ids.push(id);
        }
        assert_eq!(table.len(), 201);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(*id, AtomId(i as u32 + 1));
            assert_eq!(table.intern(&format!("atom-{i}")), *id);
        }
    }

    #[test]
    fn get_ascii_lower_matches_case_and_long_inputs() {
        let mut table = AtomTable::new();
        let id = table.intern("font-family");
        assert_eq!(table.get_ascii_lower("FONT-FAMILY"), Some(id));
        assert_eq!(table.get_ascii_lower("font-family"), Some(id));
        assert_eq!(table.get_ascii_lower("FONT-FAMILY-X"), None);
        let long = "a".repeat(80);
        let long_id = table.intern(&long);
        assert_eq!(
            table.get_ascii_lower(&long.to_ascii_uppercase()),
            Some(long_id)
        );
    }

    #[test]
    fn release_lookup_keeps_gets_and_rebuilds_on_intern() {
        let mut table = AtomTable::new();
        let ids: Vec<AtomId> = (0..50).map(|i| table.intern(&format!("k{i}"))).collect();
        table.release_lookup();
        assert!(table.slots.is_empty());
        assert_eq!(table.get("k7"), Some(ids[7]));
        assert_eq!(table.get("missing"), None);
        assert_eq!(table.intern("k7"), ids[7]);
        assert!(!table.slots.is_empty());
        let fresh = table.intern("fresh");
        assert_eq!(table.resolve(fresh), "fresh");
        assert_eq!(table.get("fresh"), Some(fresh));
        assert_eq!(table.len(), 52);
        table.release_lookup();
        assert_eq!(table.intern_ascii_lowercase("FRESH"), fresh);
    }
}
