// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact single-threaded string interner shared across CSS parsing and DOM traits.

use std::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

use crate::selectors::hash_ascii_lower_64;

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

/// Finalized hash: a bare multiply-xor lets a page craft strings that all collide.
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
    ci_hashes: Vec<u64>,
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
            ci_hashes: vec![hash_ascii_lower_64("")],
        };
        table.fill_slots(4);
        table
    }

    /// Create a table pre-sized for `strings` entries totaling `bytes` UTF-8 bytes.
    pub fn with_capacity(strings: usize, bytes: usize) -> Self {
        let mut offsets = Vec::with_capacity(strings.saturating_add(1));
        offsets.extend_from_slice(&[0, 0]);
        let mut slots = vec![(0u32, 0u32); table_capacity(strings.saturating_add(1))];
        Self::place(&mut slots, hash_str(""), 1);
        let mut ci_hashes = Vec::with_capacity(strings.saturating_add(1));
        ci_hashes.push(hash_ascii_lower_64(""));
        Self {
            buf: String::with_capacity(bytes),
            offsets,
            slots,
            ci_hashes,
        }
    }

    /// Intern an exact string, returning its stable AtomId.
    pub fn intern(&mut self, value: &str) -> AtomId {
        if self.slots.is_empty() {
            self.fill_slots(table_capacity(self.count()));
        }
        let hash = hash_str(value);
        if let Some(stored) = self.find_stored(hash, value) {
            return AtomId(stored.saturating_sub(1));
        }
        let id = self.count() as u32;
        self.buf.push_str(value);
        self.offsets.push(self.buf.len() as u32);
        self.ci_hashes.push(hash_ascii_lower_64(value));
        let len = self.slots.len();
        if (id as usize + 1) * 10 > len * 7 {
            self.grow_slots(len * 2);
        }
        Self::place(&mut self.slots, hash, id + 1);
        AtomId(id)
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
            return self.scan(value);
        }
        let hash = hash_str(value);
        self.find_stored(hash, value)
            .map(|stored| AtomId(stored.saturating_sub(1)))
    }

    #[cold]
    #[inline(never)]
    fn scan(&self, value: &str) -> Option<AtomId> {
        (0..self.count())
            .find(|&index| self.entry(index) == value)
            .map(|index| AtomId(index as u32))
    }

    /// Look up an interned string by its UTF-8 bytes without requiring a `str`.
    #[inline]
    pub fn get_bytes(&self, value: &[u8]) -> Option<AtomId> {
        self.get(std::str::from_utf8(value).ok()?)
    }

    /// Case-insensitive 64-bit hash of an atom, precomputed at intern time.
    #[inline]
    pub fn ci_hash(&self, id: AtomId) -> u64 {
        self.ci_hashes.get(id.0 as usize).copied().unwrap_or(0)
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

    /// Total UTF-8 bytes stored in the slab.
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count() <= 1
    }

    /// Drop the hash index; get scans linearly and intern rebuilds it lazily.
    pub fn release_lookup(&mut self) {
        self.slots = Vec::new();
    }

    #[inline]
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
        loop {
            let Some(&(_, existing)) = slots.get(pos) else {
                return;
            };
            if existing == 0 {
                if let Some(slot) = slots.get_mut(pos) {
                    *slot = (hash, stored);
                }
                return;
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    fn find_stored(&self, hash: u32, value: &str) -> Option<u32> {
        let mask = self.slots.len().checked_sub(1)?;
        let mut pos = hash as usize & mask;
        loop {
            let &(slot_hash, stored) = self.slots.get(pos)?;
            if stored == 0 {
                return None;
            }
            if slot_hash == hash && self.entry_eq(stored - 1, value) {
                return Some(stored);
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    fn entry_eq(&self, index: u32, value: &str) -> bool {
        let index = index as usize;
        let (Some(&start), Some(&end)) = (self.offsets.get(index), self.offsets.get(index + 1))
        else {
            return false;
        };
        if end.saturating_sub(start) as usize != value.len() {
            return false;
        }
        self.buf.get(start as usize..end as usize) == Some(value)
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

    #[cold]
    #[inline(never)]
    fn grow_slots(&mut self, cap: usize) {
        let mut slots = vec![(0u32, 0u32); cap];
        for &(hash, stored) in &self.slots {
            if stored != 0 {
                Self::place(&mut slots, hash, stored);
            }
        }
        self.slots = slots;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Distinct strings that all collide under an unfinalized multiply-xor word hash.
    fn multiply_xor_collisions(count: usize) -> Vec<String> {
        const SEED: u64 = 0x517c_c1b7_2722_0a95;
        (0u32..)
            .filter_map(|i| {
                let head = format!("{:08x}", i.reverse_bits());
                let word = u64::from_le_bytes(head.as_bytes().try_into().ok()?);
                let tail = !(SEED ^ 16 ^ word).wrapping_mul(SEED);
                let tail = tail.to_le_bytes();
                let tail = std::str::from_utf8(&tail).ok().filter(|t| t.is_ascii())?;
                Some(head + tail)
            })
            .take(count)
            .collect()
    }

    #[test]
    fn crafted_strings_do_not_share_a_probe_chain() {
        let slots: std::collections::HashSet<u32> = multiply_xor_collisions(512)
            .iter()
            .map(|value| hash_str(value) & 1023)
            .collect();
        assert!(slots.len() > 256, "only {} distinct slots", slots.len());
    }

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
