// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Insertion-ordered storage of `Map` and `Set`, scanned while small and hashed once it grows.
//! Iterators hold sequence numbers, so a table can drop holes without knowing its iterators.

use super::arena::BufferBytes;
use super::{Arena, Heap};
use crate::value::Value;

/// Hashing a key and probing an index costs more than comparing it with this few others.
/// Pages create many tiny collections, which should also not pay for an index allocation.
pub(crate) const SCAN_LIMIT: usize = 4;

pub(crate) type MapData = OrderedTable<(Value, Value)>;
pub(crate) type SetData = OrderedTable<Value>;

pub(crate) trait Entry: Copy + Default {
    const HOLE: Self;
    fn key(self) -> Value;
    fn update(&mut self, newer: Self);
    fn has_gc_ref(self) -> bool;
    fn update_writes_gc_ref(self) -> bool;
    fn arena(heap: &Heap) -> &Arena<OrderedTable<Self>>;
    fn arena_mut(heap: &mut Heap) -> &mut Arena<OrderedTable<Self>>;
    fn split_mut(
        heap: &mut Heap,
    ) -> (
        &mut Arena<OrderedTable<Self>>,
        &mut crate::string::StringArena,
        &Arena<crate::bigint::BigInt>,
    );
}

impl Entry for (Value, Value) {
    const HOLE: Self = (Value::EMPTY, Value::EMPTY);

    fn key(self) -> Value {
        self.0
    }

    fn update(&mut self, newer: Self) {
        self.1 = newer.1;
    }

    fn has_gc_ref(self) -> bool {
        self.0.is_gc_managed() || self.1.is_gc_managed()
    }

    fn update_writes_gc_ref(self) -> bool {
        self.1.is_gc_managed()
    }

    fn arena(heap: &Heap) -> &Arena<MapData> {
        &heap.maps
    }

    fn arena_mut(heap: &mut Heap) -> &mut Arena<MapData> {
        &mut heap.maps
    }

    fn split_mut(
        heap: &mut Heap,
    ) -> (
        &mut Arena<OrderedTable<Self>>,
        &mut crate::string::StringArena,
        &Arena<crate::bigint::BigInt>,
    ) {
        (&mut heap.maps, &mut heap.strings, &heap.bigints)
    }
}

impl Entry for Value {
    const HOLE: Self = Value::EMPTY;

    fn key(self) -> Value {
        self
    }

    fn update(&mut self, _newer: Self) {}

    fn has_gc_ref(self) -> bool {
        self.is_gc_managed()
    }

    fn update_writes_gc_ref(self) -> bool {
        false
    }

    fn arena(heap: &Heap) -> &Arena<SetData> {
        &heap.sets
    }

    fn arena_mut(heap: &mut Heap) -> &mut Arena<SetData> {
        &mut heap.sets
    }

    fn split_mut(
        heap: &mut Heap,
    ) -> (
        &mut Arena<OrderedTable<Self>>,
        &mut crate::string::StringArena,
        &Arena<crate::bigint::BigInt>,
    ) {
        (&mut heap.sets, &mut heap.strings, &heap.bigints)
    }
}

const MIN_BUCKETS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
struct Slot(u64);

impl Slot {
    const EMPTY: Self = Self(0);

    #[inline(always)]
    const fn new(hash: u32, at: u32) -> Self {
        Self((((at + 1) as u64) << 32) | hash as u64)
    }

    #[inline(always)]
    const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline(always)]
    const fn hash(self) -> u32 {
        self.0 as u32
    }

    #[inline(always)]
    const fn at(self) -> u32 {
        ((self.0 >> 32) as u32) - 1
    }
}
enum ProbeFast {
    Hit(usize),
    Empty,
    Rest(usize),
}
#[inline(always)]
fn check_slot<E: Entry>(
    entries: &[E],
    slot: Slot,
    idx: usize,
    hash: u32,
    key: Value,
) -> Option<ProbeFast> {
    if slot.is_empty() {
        return Some(ProbeFast::Empty);
    }
    if slot.hash() != hash {
        return None;
    }
    let at = slot.at() as usize;
    let stored = entries[at].key();
    if stored.to_bits() == key.to_bits() {
        return Some(ProbeFast::Hit(at));
    }
    (!Value::both_i32(stored, key)).then_some(ProbeFast::Rest(idx))
}
#[derive(Clone, Debug, Default)]
struct IterState {
    base: u64,
    seqs: Vec<u64>,
}
/// `base + at` is the sequence number of the entry at `at`, except that `seqs` lists the
/// leading ones when a compaction left gaps. `first` skips the holes a queue leaves in front.
#[derive(Clone, Debug, Default)]
pub(crate) struct OrderedTable<E> {
    entries: Vec<E>,
    buckets: Box<[Slot]>,
    live: u32,
    first: u32,
    iter: Option<Box<IterState>>,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<OrderedTable<(Value, Value)>>>() == 32);

impl<E: Entry> super::arena::BufferBytes for OrderedTable<E> {
    fn entries(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        let entries = self.entries.capacity() * core::mem::size_of::<E>();
        let buckets = self.buckets.len() * core::mem::size_of::<Slot>();
        let iter = self.iter.as_ref().map_or(0, |iter| {
            core::mem::size_of::<IterState>() + iter.seqs.capacity() * core::mem::size_of::<u64>()
        });
        entries + buckets + iter
    }
}
impl<E: Entry> OrderedTable<E> {
    pub(crate) fn len(&self) -> usize {
        self.live as usize
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.live == 0
    }

    #[optimize(size)]
    pub(crate) fn with_first(entry: E) -> Self {
        let entries = vec![entry];
        Self {
            entries,
            buckets: Box::default(),
            live: 1,
            first: 0,
            iter: None,
        }
    }

    /// Removed entries stay in this slice as holes, whose key is `Value::EMPTY`.
    /// The collector can visit those like any other unmanaged value.
    pub(crate) fn entries(&self) -> &[E] {
        &self.entries
    }

    #[inline]
    pub(crate) fn get(&self, at: usize) -> Option<E> {
        self.entries.get(at).copied()
    }

    #[inline(always)]
    pub(crate) fn is_indexed(&self) -> bool {
        !self.buckets.is_empty()
    }

    #[inline(always)]
    pub(crate) fn needs_index(&self) -> bool {
        self.len() == SCAN_LIMIT && self.buckets.is_empty()
    }

    #[inline]
    pub(crate) fn scan(&self, same: impl Fn(Value) -> bool) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| !entry.key().is_empty() && same(entry.key()))
    }

    #[inline(always)]
    pub(crate) fn probe(&self, hash: u32, same: impl Fn(Value) -> bool) -> Option<usize> {
        let buckets = &*self.buckets;
        if buckets.is_empty() {
            return None;
        }
        let entries = self.entries.as_slice();
        let mask = buckets.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let slot = buckets[idx];
            if slot.is_empty() {
                return None;
            }
            if slot.hash() == hash && same(entries[slot.at() as usize].key()) {
                return Some(slot.at() as usize);
            }
            idx = (idx + 1) & mask;
        }
    }

    /// Checks the first two buckets of an indexed table for a bitwise match on `key`.
    /// Returns `Rest(idx)` for probe 2+ or a hash match needing full `SameValueZero`.
    #[inline(always)]
    fn probe_two(&self, hash: u32, key: Value) -> ProbeFast {
        let buckets = &*self.buckets;
        let mask = buckets.len().wrapping_sub(1);
        let idx0 = (hash as usize) & mask;
        let slot0 = buckets[idx0];
        if slot0.is_empty() {
            return ProbeFast::Empty;
        }
        let entries = self.entries.as_slice();
        if let Some(found) = check_slot(entries, slot0, idx0, hash, key) {
            return found;
        }
        let idx1 = (idx0 + 1) & mask;
        if let Some(found) = check_slot(entries, buckets[idx1], idx1, hash, key) {
            return found;
        }
        ProbeFast::Rest((idx1 + 1) & mask)
    }

    #[inline(never)]
    fn probe_rest_at(
        &self,
        mut idx: usize,
        hash: u32,
        key: Value,
        strings: &crate::string::StringArena,
        bigints: &Arena<crate::bigint::BigInt>,
    ) -> Option<usize> {
        let buckets = &*self.buckets;
        let entries = self.entries.as_slice();
        let mask = buckets.len().wrapping_sub(1);
        loop {
            let slot = buckets[idx];
            if slot.is_empty() {
                return None;
            }
            if slot.hash() == hash {
                let at = slot.at() as usize;
                if crate::builtins::collections_ops::same_value_zero_hashed(
                    entries[at].key(),
                    key,
                    strings,
                    bigints,
                ) {
                    return Some(at);
                }
            }
            idx = (idx + 1) & mask;
        }
    }

    /// Probes an already-indexed table and returns the matching entry without an inline loop.
    /// Callers must check `is_indexed()` first; collisions beyond two slots run out of line.
    #[inline(always)]
    pub(crate) fn probe_entry(
        &self,
        hash: u32,
        key: Value,
        strings: &crate::string::StringArena,
        bigints: &Arena<crate::bigint::BigInt>,
    ) -> Option<E> {
        match self.probe_two(hash, key) {
            ProbeFast::Hit(at) => {
                #[cfg(test)]
                crate::builtins::collections_ops::count_comparison();
                Some(self.entries[at])
            }
            ProbeFast::Empty => None,
            ProbeFast::Rest(idx) => {
                Some(self.entries[self.probe_rest_at(idx, hash, key, strings, bigints)?])
            }
        }
    }

    /// Reports whether an already-indexed table contains `key` without an inline loop.
    /// Callers must check `is_indexed()` first; collisions beyond two slots run out of line.
    #[inline(always)]
    pub(crate) fn probe_has(
        &self,
        hash: u32,
        key: Value,
        strings: &crate::string::StringArena,
        bigints: &Arena<crate::bigint::BigInt>,
    ) -> bool {
        match self.probe_two(hash, key) {
            ProbeFast::Hit(_) => {
                #[cfg(test)]
                crate::builtins::collections_ops::count_comparison();
                true
            }
            ProbeFast::Empty => false,
            ProbeFast::Rest(idx) => self
                .probe_rest_at(idx, hash, key, strings, bigints)
                .is_some(),
        }
    }

    /// Updates the matching entry of an indexed table in place without an inline loop.
    /// Callers must check `is_indexed()` first; returns `None` when `key` is absent.
    #[inline(always)]
    pub(crate) fn probe_update_indexed(
        &mut self,
        hash: u32,
        key: Value,
        entry: E,
        strings: &crate::string::StringArena,
        bigints: &Arena<crate::bigint::BigInt>,
    ) -> Option<usize> {
        match self.probe_two(hash, key) {
            ProbeFast::Hit(at) => {
                #[cfg(test)]
                crate::builtins::collections_ops::count_comparison();
                self.entries[at].update(entry);
                Some(at)
            }
            ProbeFast::Empty => None,
            ProbeFast::Rest(idx) => {
                let at = self.probe_rest_at(idx, hash, key, strings, bigints)?;
                self.entries[at].update(entry);
                Some(at)
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn build_index(&mut self, mut hash: impl FnMut(Value) -> u32) {
        let mut buckets = vec![Slot::EMPTY; MIN_BUCKETS].into_boxed_slice();
        for (at, entry) in self.entries.iter().enumerate() {
            if !entry.key().is_empty() {
                insert_slot(&mut buckets, hash(entry.key()), at);
            }
        }
        self.buckets = buckets;
    }

    #[inline]
    pub(crate) fn update(&mut self, at: usize, entry: E) {
        self.entries[at].update(entry);
    }

    /// Reserves room for `extra` more entries, so a bulk insert grows the list once.
    pub(crate) fn reserve(&mut self, extra: usize) {
        let len = self.entries.len();
        if len + extra > self.entries.capacity() {
            self.entries.reserve(extra);
        }
    }

    /// The caller has looked the key up, so it knows that it is absent and whether it needed
    /// a hash. An indexed table must always be given one.
    #[inline]
    pub(crate) fn push(&mut self, entry: E, hash: Option<u32>) {
        if let Some(hash) = hash
            && !self.buckets.is_empty()
        {
            if (self.live as usize + 1) * 4 > self.buckets.len() * 3 {
                let next = self.buckets.len() * 2;
                rehash_buckets(&mut self.buckets, next);
            }
            insert_slot(&mut self.buckets, hash, self.entries.len());
        }
        let cap = self.entries.capacity();
        if self.entries.len() == cap && cap < 2 {
            self.entries.reserve_exact(1);
        }
        self.entries.push(entry);
        self.live += 1;
    }

    /// Probes an indexed table, returning `Ok(entry_index)` on hit or `Err(empty_bucket)` on miss.
    /// Callers must only invoke this when `is_indexed()` is true.
    #[inline(always)]
    pub(crate) fn probe_or_empty(
        &self,
        hash: u32,
        same: impl Fn(Value) -> bool,
    ) -> Result<usize, usize> {
        let buckets = &*self.buckets;
        let entries = self.entries.as_slice();
        let mask = buckets.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let slot = buckets[idx];
            if slot.is_empty() {
                return Err(idx);
            }
            if slot.hash() == hash && same(entries[slot.at() as usize].key()) {
                return Ok(slot.at() as usize);
            }
            idx = (idx + 1) & mask;
        }
    }

    /// Probes an indexed table, returning `(bucket_index, entry_index)` on a match.
    /// Letting `remove` reuse `bucket_index` avoids a second probe loop on deletion.
    #[inline(always)]
    pub(crate) fn probe_bucket(
        &self,
        hash: u32,
        same: impl Fn(Value) -> bool,
    ) -> Option<(usize, usize)> {
        let buckets = &*self.buckets;
        let entries = self.entries.as_slice();
        let mask = buckets.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let slot = buckets[idx];
            if slot.is_empty() {
                return None;
            }
            if slot.hash() == hash && same(entries[slot.at() as usize].key()) {
                return Some((idx, slot.at() as usize));
            }
            idx = (idx + 1) & mask;
        }
    }

    /// Appends `entry` into an indexed table at `empty_bucket` when neither buffer grows.
    /// Returns `None` when `entries` or `buckets` must resize so the caller accounts for bytes.
    #[inline(always)]
    pub(crate) fn try_push_indexed_at(
        &mut self,
        entry: E,
        hash: u32,
        empty_bucket: usize,
    ) -> Option<usize> {
        let end = self.entries.len();
        let next_live = self.live as usize + 1;
        if end == self.entries.capacity() || next_live * 4 > self.buckets.len() * 3 {
            return None;
        }
        self.buckets[empty_bucket] = Slot::new(hash, end as u32);
        self.entries.push(entry);
        self.live = next_live as u32;
        Some(end)
    }

    /// Grows whichever buffer is full and appends `entry` to an indexed table.
    /// Caller must compute and apply the `buffer_bytes` delta in the owning arena.
    #[cold]
    #[inline(never)]
    pub(crate) fn push_indexed_grow(&mut self, entry: E, hash: u32, empty_bucket: usize) -> usize {
        let end = self.entries.len();
        let next_live = self.live as usize + 1;
        if next_live * 4 > self.buckets.len() * 3 {
            let next = self.buckets.len() * 2;
            rehash_buckets(&mut self.buckets, next);
            insert_slot(&mut self.buckets, hash, end);
        } else {
            self.buckets[empty_bucket] = Slot::new(hash, end as u32);
        }
        self.entries.push(entry);
        self.live = next_live as u32;
        end
    }

    /// Appends `entry` to an unindexed table when it fits without growing or indexing.
    /// Returns `None` when `entries` must grow or `SCAN_LIMIT` has been reached.
    #[inline(always)]
    pub(crate) fn try_push_small(&mut self, entry: E) -> Option<usize> {
        let end = self.entries.len();
        if end == self.entries.capacity() || self.live as usize == SCAN_LIMIT {
            return None;
        }
        self.entries.push(entry);
        self.live += 1;
        Some(end)
    }

    /// Clears a small table whose buffers and iterator state box stay unchanged.
    /// Returns `false` when buffers must be freed or iterator state allocated.
    #[inline(always)]
    pub(crate) fn clear_if_small_unchanged(&mut self) -> bool {
        if !self.buckets.is_empty() || self.entries.capacity() > 2 * SCAN_LIMIT {
            return false;
        }
        let Some(iter) = self.iter.as_deref_mut() else {
            return self.entries.is_empty();
        };
        iter.base += self.entries.len() as u64;
        iter.seqs.clear();
        self.entries.clear();
        self.live = 0;
        self.first = 0;
        true
    }

    /// Clears an emptied table or compacts a sparse one, returning `(compacted, bytes_delta)`.
    /// Kept out of line so `keyed::remove` stays small on the common non-compacting path.
    #[cold]
    #[inline(never)]
    fn finish_remove_cold(&mut self, empty: bool) -> (bool, Option<(usize, usize)>) {
        if empty {
            if self.clear_if_small_unchanged() {
                return (false, None);
            }
            let before = self.buffer_bytes();
            self.clear();
            return (false, Some((before, self.buffer_bytes())));
        }
        let before = self.buffer_bytes();
        self.compact();
        (true, Some((before, self.buffer_bytes())))
    }

    /// Removes entry `at` using its known `bucket_idx`, returning `(compacted, bytes_delta)`.
    /// Skips `buffer_bytes` calculation on the common path where no clear or compaction runs.
    #[inline]
    pub(crate) fn remove_at_with_bytes(
        &mut self,
        at: usize,
        bucket_idx: Option<usize>,
    ) -> (bool, Option<(usize, usize)>) {
        self.entries[at] = E::HOLE;
        self.live -= 1;
        if self.live == 0 {
            return self.finish_remove_cold(true);
        }
        if let Some(hole) = bucket_idx
            && !self.buckets.is_empty()
        {
            remove_slot_at(&mut self.buckets, hole);
        }
        while self.entries[self.first as usize].key().is_empty() {
            self.first += 1;
        }
        if self.entries.len() - self.len() <= self.len().max(SCAN_LIMIT) {
            return (false, None);
        }
        self.finish_remove_cold(false)
    }

    /// Returns whether other entries have moved.
    #[cfg(test)]
    pub(crate) fn remove(&mut self, at: usize, hash: Option<u32>) -> bool {
        self.entries[at] = E::HOLE;
        self.live -= 1;
        if self.live == 0 {
            self.clear();
            return false;
        }
        if let Some(hash) = hash
            && !self.buckets.is_empty()
        {
            remove_slot(&mut self.buckets, hash, at as u32);
        }
        while self.entries[self.first as usize].key().is_empty() {
            self.first += 1;
        }
        let is_sparse = self.entries.len() - self.len() > self.len().max(SCAN_LIMIT);
        if is_sparse {
            self.compact();
        }
        is_sparse
    }

    #[optimize(size)]
    pub(crate) fn clear(&mut self) {
        let next_base = self.base() + self.entries.len() as u64;
        self.entries.clear();
        self.entries.shrink_to(2 * SCAN_LIMIT);
        self.buckets = Box::default();
        self.live = 0;
        self.first = 0;
        if next_base == 0 {
            self.iter = None;
        } else {
            let iter = self
                .iter
                .get_or_insert_with(|| Box::new(IterState::default()));
            iter.base = next_base;
            iter.seqs.clear();
        }
    }

    /// `cursor` is the lowest sequence number not visited yet, so a walk also meets the entries
    /// that are added behind it later, and survives removals, `clear` and compaction.
    #[inline]
    pub(crate) fn next_live(&self, cursor: &mut u64) -> Option<E> {
        if self.iter.is_some() {
            return self.next_live_cold(cursor);
        }
        let start = (*cursor as usize).max(self.first as usize);
        let &entry = self.entries.get(start)?;
        if !entry.key().is_empty() {
            *cursor = (start + 1) as u64;
            return Some(entry);
        }
        self.next_live_scan(start + 1, cursor)
    }

    #[cold]
    #[inline(never)]
    fn next_live_scan(&self, start: usize, cursor: &mut u64) -> Option<E> {
        let rest = self.entries.get(start..)?;
        let skipped = rest.iter().position(|entry| !entry.key().is_empty())?;
        *cursor = (start + skipped + 1) as u64;
        Some(rest[skipped])
    }

    /// Returns the live entry at `cursor` when no compaction state is active and the slot is
    /// occupied. Tombstones, compacted tables, and the end return `None` for the slow path.
    #[inline(always)]
    pub(crate) fn fast_live_at(&self, cursor: u64) -> Option<(E, u64)> {
        if self.iter.is_some() {
            return None;
        }
        let start = (cursor as usize).max(self.first as usize);
        let &entry = self.entries.get(start)?;
        if entry.key().is_empty() {
            return None;
        }
        Some((entry, (start + 1) as u64))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn next_live_cold(&self, cursor: &mut u64) -> Option<E> {
        let start = self.position(*cursor);
        let rest = self.entries.get(start..)?;
        let skipped = rest.iter().position(|entry| !entry.key().is_empty())?;
        *cursor = self.seq(start + skipped) + 1;
        Some(rest[skipped])
    }

    fn base(&self) -> u64 {
        self.iter.as_ref().map_or(0, |iter| iter.base)
    }

    fn seqs(&self) -> &[u64] {
        self.iter
            .as_deref()
            .map_or(&[], |iter| iter.seqs.as_slice())
    }

    fn seq(&self, at: usize) -> u64 {
        let listed = self.seqs().get(at).copied();
        listed.unwrap_or(self.base() + at as u64)
    }

    fn position(&self, seq: u64) -> usize {
        let seqs = self.seqs();
        let base = self.base();
        let at = if seq < base + seqs.len() as u64 {
            seqs.partition_point(|&listed| listed < seq)
        } else {
            (seq - base) as usize
        };
        at.max(self.first as usize)
    }

    #[optimize(size)]
    fn compact(&mut self) {
        let mut moved = Vec::with_capacity(self.entries.len());
        let mut seqs = Vec::with_capacity(self.len());
        for (at, entry) in self.entries.iter().enumerate() {
            moved.push(seqs.len() as u32);
            if !entry.key().is_empty() {
                seqs.push(self.seq(at));
            }
        }
        let next_base = self.base() + (self.entries.len() - seqs.len()) as u64;
        self.first = 0;
        self.entries.retain(|entry| !entry.key().is_empty());
        let oversized = self.entries.capacity() > 4 * self.entries.len();
        if oversized {
            self.entries.shrink_to(2 * self.entries.len());
        }
        if self.len() <= SCAN_LIMIT {
            self.buckets = Box::default();
        } else if !self.buckets.is_empty() {
            for slot in &mut self.buckets {
                if !slot.is_empty() {
                    *slot = Slot::new(slot.hash(), moved[slot.at() as usize]);
                }
            }
            if oversized {
                let target = (self.len() * 2).next_power_of_two().max(MIN_BUCKETS);
                if target < self.buckets.len() {
                    rehash_buckets(&mut self.buckets, target);
                }
            }
        }
        let keep_seqs = !seqs.is_empty() && seqs.first() != Some(&next_base);
        if next_base == 0 && !keep_seqs {
            self.iter = None;
        } else {
            let iter = self
                .iter
                .get_or_insert_with(|| Box::new(IterState::default()));
            iter.base = next_base;
            iter.seqs = if keep_seqs { seqs } else { Vec::new() };
        }
    }
}

fn insert_slot(buckets: &mut [Slot], hash: u32, at: usize) {
    let mask = buckets.len() - 1;
    let mut idx = (hash as usize) & mask;
    while !buckets[idx].is_empty() {
        idx = (idx + 1) & mask;
    }
    buckets[idx] = Slot::new(hash, at as u32);
}

#[cold]
#[inline(never)]
fn rehash_buckets(buckets: &mut Box<[Slot]>, new_len: usize) {
    let mut next = vec![Slot::EMPTY; new_len].into_boxed_slice();
    for slot in buckets.iter().copied() {
        if !slot.is_empty() {
            insert_slot(&mut next, slot.hash(), slot.at() as usize);
        }
    }
    *buckets = next;
}

#[cfg(test)]
fn remove_slot(buckets: &mut [Slot], hash: u32, at: u32) {
    let mask = buckets.len() - 1;
    let mut hole = (hash as usize) & mask;
    loop {
        let slot = buckets[hole];
        if slot.is_empty() {
            return;
        }
        if slot.at() == at {
            break;
        }
        hole = (hole + 1) & mask;
    }
    remove_slot_at(buckets, hole);
}

fn remove_slot_at(buckets: &mut [Slot], mut hole: usize) {
    let mask = buckets.len() - 1;
    let mut cur = (hole + 1) & mask;
    loop {
        let next = buckets[cur];
        if next.is_empty() {
            buckets[hole] = Slot::EMPTY;
            return;
        }
        let ideal = (next.hash() as usize) & mask;
        if (hole.wrapping_sub(ideal) & mask) < (cur.wrapping_sub(ideal) & mask) {
            buckets[hole] = next;
            hole = cur;
        }
        cur = (cur + 1) & mask;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn int(value: i32) -> Value {
        Value::from_i32(value)
    }
    struct Model {
        table: SetData,
        hash: fn(Value) -> u32,
    }
    impl Model {
        fn new(hash: fn(Value) -> u32) -> Self {
            let table = SetData::default();
            Self { table, hash }
        }
        fn locate(&self, key: Value) -> (Option<usize>, Option<u32>) {
            if !self.table.is_indexed() {
                return (self.table.scan(|stored| stored == key), None);
            }
            let hash = (self.hash)(key);
            (self.table.probe(hash, |stored| stored == key), Some(hash))
        }
        fn add(&mut self, key: i32) {
            let (at, mut hash) = self.locate(int(key));
            assert_eq!(at, None, "{key} is present");
            if self.table.needs_index() {
                self.table.build_index(self.hash);
                hash = Some((self.hash)(int(key)));
            }
            self.table.push(int(key), hash);
        }
        fn remove(&mut self, key: i32) {
            let (at, hash) = self.locate(int(key));
            self.table.remove(at.expect("present"), hash);
        }
        fn rest(&self, cursor: &mut u64) -> Vec<i32> {
            core::iter::from_fn(|| self.table.next_live(cursor))
                .map(|value| value.as_i32().expect("integer"))
                .collect()
        }
    }
    fn low_bits(value: Value) -> u32 {
        value.to_bits() as u32
    }
    #[test]
    fn small_tables_stay_small_through_churn() {
        let mut model = Model::new(low_bits);
        let limit = SCAN_LIMIT as i32;
        for key in 0..1000 {
            model.add(key);
            if key >= limit {
                model.remove(key - limit);
            }
            assert!(model.table.entries.len() <= 2 * SCAN_LIMIT + 1);
        }
        let mut model = Model::new(low_bits);
        for key in 0..1000 {
            model.add(key);
            model.remove(key);
            model.add(key);
            model.remove(key);
        }
        assert!(model.table.buckets.is_empty() && model.table.seqs().is_empty());
        assert_eq!(model.table.entries.len(), 0);
        assert!(model.table.entries.capacity() <= 2 * SCAN_LIMIT);
    }
    #[test]
    fn queues_reuse_their_storage_and_find_their_head_at_once() {
        let mut model = Model::new(low_bits);
        (0..100).for_each(|key| model.add(key));
        for key in 100..5000 {
            let head = model.table.entries[model.table.first as usize];
            assert_eq!(head, int(key - 100));
            assert_eq!(model.table.next_live(&mut 0), Some(head));
            model.remove(key - 100);
            model.add(key);
            assert!(model.table.entries.len() <= 202);
            assert!(model.table.seqs().is_empty());
        }
        assert_eq!(model.rest(&mut 0), (4900..5000).collect::<Vec<_>>());
    }
    #[test]
    fn colliding_hashes_still_find_and_remove_the_right_entry() {
        let mut model = Model::new(|_| 7);
        (0..40).for_each(|key| model.add(key));
        (0..40).step_by(3).for_each(|key| model.remove(key));
        for key in 0..40 {
            assert_eq!(model.locate(int(key)).0.is_some(), key % 3 != 0, "{key}");
        }
    }
    #[test]
    fn walks_continue_across_uneven_compaction_and_clear() {
        let mut model = Model::new(low_bits);
        for key in 0..100 {
            model.add(key);
        }
        let mut cursors = [0, 10, 11, 90];
        for key in (0..100).filter(|key| key % 10 != 0) {
            model.remove(key);
        }
        assert!(model.table.entries.len() < 40);
        assert!(!model.table.seqs().is_empty());
        model.add(100);
        let tens: Vec<i32> = (0..=10).map(|ten| ten * 10).collect();
        let expected = [&tens[..], &tens[1..], &tens[2..], &tens[9..]];
        for (cursor, expected) in cursors.iter_mut().zip(expected) {
            assert_eq!(model.rest(cursor), expected);
        }
        model.table.clear();
        model.add(5);
        cursors
            .iter_mut()
            .for_each(|c| assert_eq!(model.rest(c), [5]));
    }
    #[test]
    fn backward_shift_deletion_preserves_wrap_around_chains() {
        fn near_end(value: Value) -> u32 {
            match value.as_i32().expect("integer") {
                0..=2 => 14,
                4..=5 => 15,
                7 | 8 => 0,
                _ => 8,
            }
        }
        let keys = [7, 0, 1, 2, 4, 5, 8, 9, 10, 11, 12];
        let mut model = Model::new(near_end);
        keys.iter().for_each(|&key| model.add(key));
        assert!(model.table.is_indexed());
        assert_eq!(model.table.buckets.len(), MIN_BUCKETS);
        let mut gone = Vec::new();
        for removed in [0, 7, 2, 4] {
            model.remove(removed);
            gone.push(removed);
            for &key in &keys {
                assert_eq!(
                    model.locate(int(key)).0.is_some(),
                    !gone.contains(&key),
                    "after removing {removed}, key {key}"
                );
            }
        }
    }
    #[test]
    fn drained_tables_give_their_memory_back() {
        let mut model = Model::new(low_bits);
        (0..10_000).for_each(|key| model.add(key));
        (3..10_000).for_each(|key| model.remove(key));
        assert!(!model.table.is_indexed());
        assert!(model.table.entries.capacity() <= 64);
        assert_eq!(model.rest(&mut 0), [0, 1, 2]);
    }
    #[test]
    fn first_entries_grow_from_one_to_two_to_four() {
        let mut table = OrderedTable::with_first((int(1), int(10)));
        assert_eq!(table.entries.capacity(), 1);
        assert_eq!(table.len(), 1);
        assert!(table.iter.is_none());
        table.push((int(2), int(20)), None);
        assert_eq!(table.entries.capacity(), 2);
        assert_eq!(table.len(), 2);
        table.push((int(3), int(30)), None);
        assert_eq!(table.entries.capacity(), 4);
        assert_eq!(table.len(), 3);
        let mut cursor = 0;
        assert_eq!(table.next_live(&mut cursor), Some((int(1), int(10))));
        assert_eq!(table.next_live(&mut cursor), Some((int(2), int(20))));
        assert_eq!(table.next_live(&mut cursor), Some((int(3), int(30))));
        assert_eq!(table.next_live(&mut cursor), None);
        table.clear();
        assert!(table.iter.is_some());
        assert_eq!(table.len(), 0);
        table.push((int(4), int(40)), None);
        assert_eq!(table.next_live(&mut 0), Some((int(4), int(40))));
    }
}
