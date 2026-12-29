// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact single-threaded string interner shared across CSS parsing and DOM traits.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::hash::{hash_text, seed_key};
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

static NEXT_SEED: AtomicU64 = AtomicU64::new(0);

/// Per-table secret seed: the process key and a counter, SplitMix64-mixed.
pub(crate) fn next_hash_seed() -> u64 {
    let count = NEXT_SEED.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let mut seed = count.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ seed_key();
    seed ^= seed >> 30;
    seed = seed.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    seed ^ (seed >> 31)
}

/// Key the hash with the table seed, so a page cannot craft names that all collide.
pub(crate) fn seeded_hash(seed: u64, value: &str) -> u32 {
    hash_text(value.as_bytes(), seed) as u32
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
    let target = count.saturating_mul(10);
    let mut cap = 8usize;
    while cap.saturating_mul(7) < target {
        let next = cap.saturating_mul(2);
        if next == cap {
            break;
        }
        cap = next;
    }
    cap
}

/// 7-bit h2 fingerprint with the MSB set, so 0x00 means EMPTY.
const fn h2_tag(hash: u32) -> u8 {
    0x80 | ((hash >> 25) as u8)
}

/// Mycroft has-byte: bit 7 of each byte lane is set for a candidate match.
#[inline(always)]
fn match_byte(word: u64, byte: u8) -> u64 {
    let x = word ^ (u64::from(byte) * 0x0101_0101_0101_0101);
    (x.wrapping_sub(0x0101_0101_0101_0101)) & !x & 0x8080_8080_8080_8080
}

/// Per-document single-threaded string interner backed by one UTF-8 slab.
#[derive(Clone, Debug)]
pub struct AtomTable {
    seed: u64,
    buf: String,
    offsets: Vec<u32>,
    ctrl: Vec<u8>,
    slot_ids: Vec<u32>,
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
        let mut table = Self::new_without_ci_hashes();
        table.ci_hashes.push(hash_ascii_lower_64(""));
        table
    }

    /// Table without the precomputed case-insensitive hashes; ci_hash recomputes them.
    pub(crate) fn new_without_ci_hashes() -> Self {
        let mut table = Self {
            seed: next_hash_seed(),
            buf: String::new(),
            offsets: vec![0, 0],
            ctrl: Vec::new(),
            slot_ids: Vec::new(),
            ci_hashes: Vec::new(),
        };
        table.fill_slots(table_capacity(1));
        table
    }

    /// Create a table pre-sized for `strings` entries totaling `bytes` UTF-8 bytes.
    pub fn with_capacity(strings: usize, bytes: usize) -> Self {
        let seed = next_hash_seed();
        let mut offsets = Vec::with_capacity(strings.saturating_add(2));
        offsets.extend_from_slice(&[0, 0]);
        let cap = table_capacity(strings.saturating_add(1));
        let (mut ctrl, mut slot_ids) = Self::empty_slots(cap);
        Self::place(&mut ctrl, &mut slot_ids, seeded_hash(seed, ""), 1);
        let mut ci_hashes = Vec::with_capacity(strings.saturating_add(1));
        ci_hashes.push(hash_ascii_lower_64(""));
        Self {
            seed,
            buf: String::with_capacity(bytes),
            offsets,
            ctrl,
            slot_ids,
            ci_hashes,
        }
    }

    /// Intern an exact string, returning its stable AtomId.
    pub fn intern(&mut self, value: &str) -> AtomId {
        if self.slot_ids.is_empty() {
            self.fill_slots(table_capacity(self.count()));
        }
        let hash = seeded_hash(self.seed, value);
        if let Some(stored) = self.find_stored(hash, value) {
            return AtomId(stored.saturating_sub(1));
        }
        let id = self.count() as u32;
        self.buf.push_str(value);
        self.offsets.push(self.buf.len() as u32);
        if !self.ci_hashes.is_empty() {
            self.ci_hashes.push(hash_ascii_lower_64(value));
        }
        let len = self.slot_ids.len();
        if (u64::from(id) + 1) * 10 > len as u64 * 7 {
            self.grow_slots(len * 2);
        } else {
            Self::place(&mut self.ctrl, &mut self.slot_ids, hash, id + 1);
        }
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
        if self.slot_ids.is_empty() {
            return self.scan(value);
        }
        let hash = seeded_hash(self.seed, value);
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
        if let Some(&hash) = self.ci_hashes.get(id.0 as usize) {
            return hash;
        }
        self.computed_ci_hash(id)
    }

    /// Fallback for tables built without hashes: recompute, or 0 past the end.
    #[cold]
    #[inline(never)]
    fn computed_ci_hash(&self, id: AtomId) -> u64 {
        if !self.ci_hashes.is_empty() || (id.0 as usize) >= self.count() {
            return 0;
        }
        hash_ascii_lower_64(self.entry(id.0 as usize))
    }

    /// Whole precomputed hash table; empty for tables built without hashes.
    #[inline]
    pub(crate) fn ci_hashes(&self) -> &[u64] {
        &self.ci_hashes
    }

    /// Resolve an AtomId back to its string slice.
    #[inline]
    pub fn resolve(&self, id: AtomId) -> &str {
        self.entry(id.0 as usize)
    }

    /// Resolve an AtomId to its raw UTF-8 bytes, skipping char-boundary checks.
    #[inline]
    pub fn resolve_bytes(&self, id: AtomId) -> &[u8] {
        self.entry_bytes(id.0 as usize)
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
        self.ctrl = Vec::new();
        self.slot_ids = Vec::new();
        self.buf.shrink_to_fit();
        self.offsets.shrink_to_fit();
        // Presence scans read these hashes, so only the spare capacity goes.
        self.ci_hashes.shrink_to_fit();
    }

    #[inline]
    fn count(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    fn span(offsets: &[u32], index: usize) -> Option<(usize, usize)> {
        let end = index.checked_add(2)?;
        let pair = offsets.get(index..end)?;
        let [start, end] = *pair else {
            return None;
        };
        Some((start as usize, end as usize))
    }

    #[inline]
    fn entry(&self, index: usize) -> &str {
        let Some((start, end)) = Self::span(&self.offsets, index) else {
            return "";
        };
        self.buf.get(start..end).unwrap_or("")
    }

    #[inline]
    fn entry_bytes(&self, index: usize) -> &[u8] {
        let Some((start, end)) = Self::span(&self.offsets, index) else {
            return b"";
        };
        self.buf.as_bytes().get(start..end).unwrap_or(b"")
    }

    fn empty_slots(cap: usize) -> (Vec<u8>, Vec<u32>) {
        (vec![0u8; cap + 8], vec![0u32; cap])
    }

    #[inline(always)]
    fn load_word(ctrl: &[u8], pos: usize) -> Option<u64> {
        let bytes: [u8; 8] = ctrl.get(pos..pos + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    }

    fn place(ctrl: &mut [u8], slot_ids: &mut [u32], hash: u32, stored: u32) {
        let cap = slot_ids.len();
        let Some(mask) = cap.checked_sub(1) else {
            return;
        };
        let tag = h2_tag(hash);
        let mut pos = hash as usize & mask;
        loop {
            let Some(word) = Self::load_word(ctrl, pos) else {
                return;
            };
            let empty = match_byte(word, 0);
            if empty == 0 {
                pos = (pos + 8) & mask;
                continue;
            }
            let lane = (empty.trailing_zeros() >> 3) as usize;
            let idx = (pos + lane) & mask;
            if let Some(slot) = slot_ids.get_mut(idx) {
                *slot = stored;
            }
            if let Some(byte) = ctrl.get_mut(idx) {
                *byte = tag;
            }
            if let Some(byte) = ctrl.get_mut(cap + idx) {
                *byte = tag;
            }
            return;
        }
    }

    #[inline]
    fn find_stored(&self, hash: u32, value: &str) -> Option<u32> {
        // EMPTY is always id 0, whose stored slot value is 1.
        if value.is_empty() {
            return Some(1);
        }
        let slot_ids = self.slot_ids.as_slice();
        let ctrl = self.ctrl.as_slice();
        let offsets = self.offsets.as_slice();
        let buf = self.buf.as_bytes();
        let mask = slot_ids.len().checked_sub(1)?;
        let tag = h2_tag(hash);
        let mut pos = hash as usize & mask;
        loop {
            let word = Self::load_word(ctrl, pos)?;
            let mut hits = match_byte(word, tag);
            while hits != 0 {
                let lane = (hits.trailing_zeros() >> 3) as usize;
                hits &= hits - 1;
                let Some(&stored) = slot_ids.get((pos + lane) & mask) else {
                    continue;
                };
                if stored != 0 && Self::entry_eq(offsets, buf, stored - 1, value) {
                    return Some(stored);
                }
            }
            if match_byte(word, 0) != 0 {
                return None;
            }
            pos = (pos + 8) & mask;
        }
    }

    #[inline]
    fn entry_eq(offsets: &[u32], buf: &[u8], index: u32, value: &str) -> bool {
        let Some((start, end)) = Self::span(offsets, index as usize) else {
            return false;
        };
        let Some(span) = buf.get(start..end) else {
            return false;
        };
        span == value.as_bytes()
    }

    #[cold]
    #[inline(never)]
    fn fill_slots(&mut self, cap: usize) {
        let cap = cap.max(8);
        // Free the old index first so a grow holds one index, not two.
        self.ctrl = Vec::new();
        self.slot_ids = Vec::new();
        let (mut ctrl, mut slot_ids) = Self::empty_slots(cap);
        for index in 0..self.count() {
            let hash = seeded_hash(self.seed, self.entry(index));
            Self::place(&mut ctrl, &mut slot_ids, hash, index as u32 + 1);
        }
        self.ctrl = ctrl;
        self.slot_ids = slot_ids;
    }

    #[cold]
    #[inline(never)]
    fn grow_slots(&mut self, cap: usize) {
        self.fill_slots(cap);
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
            .map(|value| seeded_hash(0x243f_6a88_85a3_08d3, value) & 1023)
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

    fn assert_mirror(table: &AtomTable) {
        let cap = table.slot_ids.len();
        if cap == 0 {
            assert!(table.ctrl.is_empty());
            return;
        }
        assert_eq!(table.ctrl.len(), cap + 8);
        assert_eq!(&table.ctrl[cap..cap + 8], &table.ctrl[..8]);
    }

    #[test]
    fn empty_table_has_mirrored_control_bytes() {
        let table = AtomTable::new();
        assert_eq!(table.slot_ids.len(), 8);
        assert_mirror(&table);
        assert_eq!(table.get(""), Some(AtomId::EMPTY));
        assert_eq!(table.get("missing"), None);
        assert_eq!(table.ctrl[..8].iter().filter(|&&b| b != 0).count(), 1);
        assert!(table.ctrl.iter().all(|&b| b == 0 || b & 0x80 != 0));
    }

    #[test]
    fn single_item_is_found_and_mirrored() {
        let mut table = AtomTable::new();
        let id = table.intern("div");
        assert_eq!(table.get("div"), Some(id));
        assert_eq!(table.intern("div"), id);
        assert_eq!(table.resolve(id), "div");
        assert_mirror(&table);
        assert_eq!(table.get("sp"), None);
        assert_eq!(table.slot_ids.iter().filter(|&&s| s != 0).count(), 2);
    }

    #[test]
    fn probe_wraps_through_mirror_tail() {
        let mut table = AtomTable::new();
        let cap = table.slot_ids.len();
        let tail_start = cap - 2;
        let mask = cap - 1;
        let seed = table.seed;
        let late = (0u32..10_000)
            .map(|i| format!("late-{i}"))
            .find(|s| seeded_hash(seed, s) as usize & mask == tail_start)
            .expect("tail key");
        let head = (0u32..10_000)
            .map(|i| format!("head-{i}"))
            .find(|s| seeded_hash(seed, s) as usize & mask == 0)
            .expect("head key");
        let late_id = table.intern(&late);
        let head_id = table.intern(&head);
        assert_eq!(table.slot_ids.len(), cap);
        assert_mirror(&table);
        assert_eq!(table.get(&late), Some(late_id));
        assert_eq!(table.get(&head), Some(head_id));
        let head_slot = table
            .slot_ids
            .iter()
            .position(|&s| s == head_id.0 + 1)
            .expect("head slot");
        let lane = (head_slot + cap - tail_start) % cap;
        let word = AtomTable::load_word(&table.ctrl, tail_start).expect("word");
        let hits = match_byte(word, h2_tag(seeded_hash(seed, &head)));
        assert_ne!(hits & (0x80u64 << (lane * 8)), 0);
    }

    #[test]
    fn swar_table_grows_past_five_hundred_atoms() {
        let mut table = AtomTable::new();
        let mut ids = Vec::new();
        for i in 0..600 {
            let text = format!("swar-{i}");
            let id = table.intern(&text);
            assert_eq!(table.resolve(id), text);
            assert_mirror(&table);
            ids.push((id, text));
        }
        assert!(table.slot_ids.len() >= 1024);
        assert_eq!(table.len(), 601);
        for (id, text) in &ids {
            assert_eq!(table.get(text), Some(*id));
            assert_eq!(table.intern(text), *id);
        }
        assert_eq!(table.get("swar-missing"), None);
    }

    #[test]
    fn swar_probe_rejects_non_matches() {
        let mut table = AtomTable::with_capacity(4, 16);
        let mut ids = Vec::new();
        for i in 0..40 {
            ids.push(table.intern(&format!("neg-{i}")));
        }
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(table.get(&format!("neg-{i}")), Some(*id));
            assert_eq!(table.get(&format!("neg-{i}x")), None);
            assert_eq!(table.get(&format!("neg-{}", i + 1000)), None);
        }
        assert_eq!(table.get_bytes(b"neg-7"), Some(ids[7]));
        assert_eq!(table.get_bytes(&[0xff, 0xfe]), None);
        assert_eq!(table.resolve(AtomId(u32::MAX)), "");
    }

    #[test]
    fn span_rejects_overflowing_index() {
        let table = AtomTable::new();
        assert_eq!(AtomTable::span(&table.offsets, usize::MAX), None);
        assert_eq!(AtomTable::span(&table.offsets, usize::MAX - 1), None);
        assert_eq!(AtomTable::span(&table.offsets, 0), Some((0, 0)));
    }

    #[test]
    fn match_byte_flags_only_present_lanes() {
        assert_eq!(match_byte(0, 0), 0x8080_8080_8080_8080);
        assert_eq!(match_byte(0, 0x80), 0);
        assert_eq!(
            match_byte(u64::from_le_bytes([0x80; 8]), 0x80),
            0x8080_8080_8080_8080
        );
        let word = u64::from_le_bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
        let hits = match_byte(word, 0x33);
        assert_eq!(hits.trailing_zeros() >> 3, 2);
        assert_ne!(hits & (0x80u64 << 16), 0);
        assert_eq!(match_byte(word, 0), 0);
        assert_eq!(h2_tag(0), 0x80);
        assert_eq!(h2_tag(u32::MAX), 0xff);
    }

    #[test]
    fn distinct_seeds_keep_case_parity() {
        let mut first = AtomTable::new();
        let mut second = AtomTable::new();
        let third = AtomTable::with_capacity(4, 16);
        assert_ne!(first.seed, second.seed);
        assert_ne!(first.seed, third.seed);
        assert_ne!(second.seed, third.seed);
        for value in ["div", "DIV", "Span", "font-family"] {
            let a = first.intern(value);
            let b = second.intern(value);
            assert_eq!(a, b);
            assert_eq!(first.resolve(a), value);
            assert_eq!(second.resolve(b), value);
            assert_eq!(first.get(value), Some(a));
            assert_eq!(second.get(value), Some(b));
            let lower = first.intern_ascii_lowercase(value);
            assert_eq!(second.intern_ascii_lowercase(value), lower);
            assert_eq!(first.get_ascii_lower(value), Some(lower));
            assert_eq!(second.get_ascii_lower(value), Some(lower));
        }
        assert_eq!(first.get("missing"), None);
        assert_eq!(second.get("missing"), None);
    }

    #[test]
    fn hashless_table_reports_the_same_ci_hashes() {
        let mut hashed = AtomTable::new();
        let mut plain = AtomTable::new_without_ci_hashes();
        assert!(plain.ci_hashes().is_empty());
        for value in ["", "div", "FONT-family", "x"] {
            let a = hashed.intern(value);
            let b = plain.intern(value);
            assert_eq!(a, b);
            assert_eq!(plain.ci_hash(a), hashed.ci_hash(a));
            assert_eq!(plain.ci_hash(a), hash_ascii_lower_64(value));
        }
        assert_eq!(plain.ci_hash(AtomId(u32::MAX)), 0);
        assert_eq!(hashed.ci_hash(AtomId(u32::MAX)), 0);
        plain.release_lookup();
        assert_eq!(plain.ci_hash(AtomId(2)), hashed.ci_hash(AtomId(2)));
    }

    #[test]
    fn release_lookup_releases_spare_capacity() {
        let mut table = AtomTable::new();
        for i in 0..500 {
            table.intern(&format!("cap-{i}"));
        }
        assert!(table.offsets.capacity() > table.offsets.len());
        assert!(table.ci_hashes.capacity() > table.ci_hashes.len());
        assert!(table.buf.capacity() > table.buf.len());
        table.release_lookup();
        assert_eq!(table.offsets.capacity(), table.offsets.len());
        assert_eq!(table.ci_hashes.capacity(), table.ci_hashes.len());
        assert_eq!(table.buf.capacity(), table.buf.len());
        assert_eq!(table.get("cap-7"), Some(AtomId(8)));
    }

    #[test]
    fn release_lookup_keeps_gets_and_rebuilds_on_intern() {
        let mut table = AtomTable::new();
        let ids: Vec<AtomId> = (0..50).map(|i| table.intern(&format!("k{i}"))).collect();
        table.release_lookup();
        assert!(table.slot_ids.is_empty());
        assert!(table.ctrl.is_empty());
        assert_mirror(&table);
        assert_eq!(table.get("k7"), Some(ids[7]));
        assert_eq!(table.get("missing"), None);
        assert_eq!(table.intern("k7"), ids[7]);
        assert!(!table.slot_ids.is_empty());
        assert_mirror(&table);
        let fresh = table.intern("fresh");
        assert_eq!(table.resolve(fresh), "fresh");
        assert_eq!(table.get("fresh"), Some(fresh));
        assert_eq!(table.len(), 52);
        table.release_lookup();
        assert_eq!(table.intern_ascii_lowercase("FRESH"), fresh);
    }
}
