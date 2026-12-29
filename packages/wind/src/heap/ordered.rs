// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Insertion-ordered storage of `Map` and `Set`, scanned while small and hashed once it grows.
//! Iterators hold sequence numbers, so a table can drop holes without knowing its iterators.

use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::arena::BufferBytes;
use super::{Arena, Heap};
use crate::value::Value;

/// Hashing a key and probing an index costs more than comparing it with this few others.
/// Pages create many tiny collections, which should also not pay for an index allocation.
pub(crate) const SCAN_LIMIT: usize = 4;

pub(crate) type MapData = OrderedTable<(Value, Value)>;
pub(crate) type SetData = OrderedTable<Value>;

pub(crate) type SplitMut<'a, E> = (
    &'a mut Arena<OrderedTable<E>>,
    &'a mut crate::string::StringArena,
    &'a Arena<crate::bigint::BigInt>,
);

pub(crate) trait Entry: Copy + Default {
    const HOLE: Self;
    fn key(self) -> Value;
    fn with_key(self, key: Value) -> Self;
    fn update(&mut self, newer: Self);
    fn has_gc_ref(self) -> bool;
    fn update_writes_gc_ref(self) -> bool;
    fn arena(heap: &Heap) -> &Arena<OrderedTable<Self>>;
    fn arena_mut(heap: &mut Heap) -> &mut Arena<OrderedTable<Self>>;
    fn split_mut(heap: &mut Heap) -> SplitMut<'_, Self>;
}

impl Entry for (Value, Value) {
    const HOLE: Self = (Value::EMPTY, Value::EMPTY);
    fn key(self) -> Value {
        self.0
    }
    fn with_key(self, key: Value) -> Self {
        (key, self.1)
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
    fn split_mut(heap: &mut Heap) -> SplitMut<'_, Self> {
        (&mut heap.maps, &mut heap.strings, &heap.bigints)
    }
}

impl Entry for Value {
    const HOLE: Self = Value::EMPTY;
    fn key(self) -> Value {
        self
    }
    fn with_key(self, key: Value) -> Self {
        key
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
    fn split_mut(heap: &mut Heap) -> SplitMut<'_, Self> {
        (&mut heap.sets, &mut heap.strings, &heap.bigints)
    }
}

const EMPTY_SLOT: u32 = u32::MAX;
const MIN_BUCKETS: usize = 16;
/// Bit 31 of `first` records that an iterator or `forEach` has observed this table.
/// Until set, `clear` and `compact` can skip allocating `IterState`.
const ITER_FLAG: u32 = 1 << 31;
const FIRST_MASK: u32 = !ITER_FLAG;

/// Packs `(hash, at)` into one `u64` so each probe reads both fields with one 64-bit load.
/// Keeping `at` in the low 32 bits avoids a shift before indexing `entries`.
#[derive(Clone, Copy, Debug)]
struct Slot(u64);

impl Slot {
    const EMPTY: Self = Self(EMPTY_SLOT as u64);
    #[inline(always)]
    const fn new(hash: u32, at: u32) -> Self {
        Self(((hash as u64) << 32) | (at as u64))
    }
    #[inline(always)]
    const fn hash(self) -> u32 {
        (self.0 >> 32) as u32
    }
    #[inline(always)]
    const fn at(self) -> u32 {
        self.0 as u32
    }
}

#[derive(Clone, Debug, Default)]
struct IterState {
    base: u64,
    seqs: Vec<u64>,
}

/// `base + at` is the sequence number of the entry at `at`, except that `seqs` lists the
/// leading ones when a compaction left gaps. `first` skips the holes a queue leaves in front.
#[derive(Debug, Default)]
pub(crate) struct OrderedTable<E> {
    entries: Vec<E>,
    buckets: Box<[Slot]>,
    live: u32,
    first: u32,
    iter: Option<Box<IterState>>,
}

impl<E: Clone> Clone for OrderedTable<E> {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            buckets: self.buckets.clone(),
            live: self.live,
            first: self.first,
            iter: self.iter.clone(),
        }
    }
}

const _: () = crate::platform::assert_size_32::<Option<OrderedTable<(Value, Value)>>>(32);

impl<E: Entry> super::arena::BufferBytes for OrderedTable<E> {
    fn entries(&self) -> usize {
        self.entries.len()
    }

    #[inline]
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
    #[inline(always)]
    pub(crate) fn mark_iterated(&mut self) {
        self.first |= ITER_FLAG;
    }

    #[inline(always)]
    fn has_iter(&self) -> bool {
        (self.first & ITER_FLAG) != 0
    }

    #[inline(always)]
    fn first_idx(&self) -> usize {
        (self.first & FIRST_MASK) as usize
    }

    #[inline(always)]
    fn set_first_idx(&mut self, idx: u32) {
        self.first = (self.first & ITER_FLAG) | idx;
    }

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
    fn probe_slot(
        &self,
        hash: u32,
        same: impl Fn(Value) -> bool,
    ) -> Result<(usize, usize, E), usize> {
        let mask = self.buckets.len().checked_sub(1).ok_or(0_usize)?;
        let mut idx = (hash as usize) & mask;
        loop {
            let slot = self.buckets[idx];
            let at = slot.at();
            if slot.hash() == hash {
                let Some(&entry) = self.entries.get(at as usize) else {
                    return Err(idx);
                };
                if same(entry.key()) {
                    return Ok((idx, at as usize, entry));
                }
            } else if at == EMPTY_SLOT {
                return Err(idx);
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline(always)]
    pub(crate) fn probe(&self, hash: u32, same: impl Fn(Value) -> bool) -> Option<usize> {
        self.probe_slot(hash, same).ok().map(|(_, at, _)| at)
    }

    #[inline(always)]
    pub(crate) fn probe_entry(&self, hash: u32, same: impl Fn(Value) -> bool) -> Option<E> {
        self.probe_slot(hash, same).ok().map(|(_, _, entry)| entry)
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
    pub(crate) fn init_empty_index(&mut self, expected: usize) {
        let cap = (expected.min(48) * 4)
            .div_ceil(3)
            .next_power_of_two()
            .max(MIN_BUCKETS);
        self.buckets = vec![Slot::EMPTY; cap].into_boxed_slice();
    }

    pub(crate) fn clone_fresh(&self) -> Self {
        if self.live == 0 {
            return Self::default();
        }
        let mut copy = Self {
            entries: self.entries.clone(),
            buckets: self.buckets.clone(),
            live: self.live,
            first: self.first & FIRST_MASK,
            iter: None,
        };
        if copy.entries.len() != copy.live as usize {
            copy.compact();
        }
        copy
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
        self.probe_slot(hash, same).map(|(_, at, _)| at)
    }

    /// Probes an indexed table and updates the matching entry in place on a hit.
    /// Avoids a second bounds check and entry-slice reload on `Map.set` updates.
    #[inline(always)]
    pub(crate) fn probe_update_or_empty(
        &mut self,
        hash: u32,
        entry: E,
        same: impl Fn(Value) -> bool,
    ) -> Result<usize, usize> {
        let mask = self.buckets.len().checked_sub(1).ok_or(0_usize)?;
        let mut idx = (hash as usize) & mask;
        loop {
            let slot = self.buckets[idx];
            let at = slot.at();
            if slot.hash() == hash {
                let Some(existing) = self.entries.get_mut(at as usize) else {
                    return Err(idx);
                };
                if same(existing.key()) {
                    existing.update(entry);
                    return Ok(at as usize);
                }
            } else if at == EMPTY_SLOT {
                return Err(idx);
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
        self.probe_slot(hash, same)
            .ok()
            .map(|(idx, at, _)| (idx, at))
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
    #[inline]
    pub(crate) fn clear_if_small_unchanged(&mut self) -> bool {
        if !self.buckets.is_empty() || self.entries.capacity() > 2 * SCAN_LIMIT {
            return false;
        }
        if let Some(iter) = self.iter.as_deref_mut() {
            iter.base += self.entries.len() as u64;
            iter.seqs.clear();
        } else if self.has_iter() && !self.entries.is_empty() {
            return false;
        }
        self.entries.clear();
        self.live = 0;
        self.set_first_idx(0);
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
        let mut first = self.first_idx();
        while self.entries[first].key().is_empty() {
            first += 1;
        }
        self.set_first_idx(first as u32);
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
        let mut first = self.first_idx();
        while self.entries[first].key().is_empty() {
            first += 1;
        }
        self.set_first_idx(first as u32);
        let is_sparse = self.entries.len() - self.len() > self.len().max(SCAN_LIMIT);
        if is_sparse {
            self.compact();
        }
        is_sparse
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn clear(&mut self) {
        let next_base = self.base() + self.entries.len() as u64;
        self.entries.clear();
        self.entries.shrink_to(2 * SCAN_LIMIT);
        self.buckets = Box::default();
        self.live = 0;
        self.set_first_idx(0);
        if !self.has_iter() || next_base == 0 {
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
        let start = (*cursor as usize).max(self.first_idx());
        let &entry = self.entries.get(start)?;
        if !entry.key().is_empty() {
            *cursor = (start + 1) as u64;
            return Some(entry);
        }
        self.next_live_scan(start + 1, cursor)
    }

    /// Marks the table as observed only on the first step so subsequent iterations avoid an
    /// unconditional store and bounds check on `first` while keeping `clear`/`compact` safe.
    #[inline]
    pub(crate) fn next_live_iterated(&mut self, cursor: &mut u64) -> Option<E> {
        let first_raw = self.first;
        if (first_raw & ITER_FLAG) == 0 {
            self.first = first_raw | ITER_FLAG;
        }
        if self.iter.is_some() {
            return self.next_live_cold(cursor);
        }
        let start = (*cursor as usize).max((first_raw & FIRST_MASK) as usize);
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
        let start = (cursor as usize).max(self.first_idx());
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
        at.max(self.first_idx())
    }

    #[inline(never)]
    #[optimize(size)]
    fn compact(&mut self) {
        let track_iter = self.has_iter();
        let mut moved = Vec::with_capacity(self.entries.len());
        let mut seqs = if track_iter {
            Vec::with_capacity(self.len())
        } else {
            Vec::new()
        };
        let mut live_seen = 0u32;
        for (at, entry) in self.entries.iter().enumerate() {
            moved.push(live_seen);
            if !entry.key().is_empty() {
                live_seen += 1;
                if track_iter {
                    seqs.push(self.seq(at));
                }
            }
        }
        let next_base = if track_iter {
            self.base() + (self.entries.len() - seqs.len()) as u64
        } else {
            0
        };
        self.set_first_idx(0);
        self.entries.retain(|entry| !entry.key().is_empty());
        let oversized = self.entries.capacity() > 4 * self.entries.len();
        if oversized {
            self.entries.shrink_to(2 * self.entries.len());
        }
        if self.len() <= SCAN_LIMIT {
            self.buckets = Box::default();
        } else if !self.buckets.is_empty() {
            for slot in &mut self.buckets {
                if slot.at() != EMPTY_SLOT {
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
        let keep_seqs = track_iter && !seqs.is_empty() && seqs.first() != Some(&next_base);
        if !track_iter || (next_base == 0 && !keep_seqs) {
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
    while buckets[idx].at() != EMPTY_SLOT {
        idx = (idx + 1) & mask;
    }
    buckets[idx] = Slot::new(hash, at as u32);
}

#[cold]
#[inline(never)]
fn rehash_buckets(buckets: &mut Box<[Slot]>, new_len: usize) {
    let mut next = vec![Slot::EMPTY; new_len].into_boxed_slice();
    for slot in buckets.iter().copied() {
        if slot.at() != EMPTY_SLOT {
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
        if slot.at() == EMPTY_SLOT {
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
        if next.at() == EMPTY_SLOT {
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
            let mut table = SetData::default();
            table.mark_iterated();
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
        for key in 0..100 {
            model.add(key);
        }
        for key in 100..5000 {
            let head = model.table.entries[model.table.first_idx()];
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
        for key in 0..40 {
            model.add(key);
        }
        for key in (0..40).step_by(3) {
            model.remove(key);
        }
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
        for cursor in &mut cursors {
            assert_eq!(model.rest(cursor), [5]);
        }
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
        for &key in &keys {
            model.add(key);
        }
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
        for key in 0..10_000 {
            model.add(key);
        }
        for key in 3..10_000 {
            model.remove(key);
        }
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
        table.mark_iterated();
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

    #[test]
    fn clear_without_iterator_skips_iter_state_allocation() {
        let mut table = OrderedTable::with_first(int(1));
        table.push(int(2), None);
        assert!(table.clear_if_small_unchanged());
        assert!(table.iter.is_none());
        assert_eq!(table.len(), 0);
        table.push(int(3), None);
        table.clear();
        assert!(table.iter.is_none());
    }
}
