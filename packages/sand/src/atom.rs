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
        Self::new_without_ci_hashes()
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
mod tests;
