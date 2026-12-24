// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Insertion-ordered storage of `Map` and `Set`, scanned while small and hashed once it grows.
//! Iterators hold sequence numbers, so a table can drop holes without knowing its iterators.

use hashbrown::HashTable;

use super::{Arena, Heap};
use crate::value::Value;

/// Hashing a key and probing an index costs more than comparing it with this few others.
/// Pages create many tiny collections, which should also not pay for an index allocation.
pub(crate) const SCAN_LIMIT: usize = 8;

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

#[derive(Clone, Copy, Debug)]
struct Slot {
    hash: u32,
    at: u32,
}

/// hashbrown reads the bucket from the low bits of a `usize` and the tag from its top bits.
/// Repeating the hash fills both on 64-bit hosts as well as on wasm32.
fn spread(hash: u32) -> u64 {
    (u64::from(hash) << 32) | u64::from(hash)
}

#[derive(Clone, Debug, Default)]
struct Side {
    index: HashTable<Slot>,
    seqs: Vec<u64>,
}

/// `base + at` is the sequence number of the entry at `at`, except that `Side::seqs` lists the
/// leading ones when a compaction left gaps. `first` skips the holes a queue leaves in front.
#[derive(Clone, Debug, Default)]
pub(crate) struct OrderedTable<E> {
    entries: Vec<E>,
    base: u64,
    live: u32,
    first: u32,
    side: Option<Box<Side>>,
}

impl<E: Entry> super::arena::BufferBytes for OrderedTable<E> {
    fn entries(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        let entries = self.entries.capacity() * core::mem::size_of::<E>();
        match &self.side {
            Some(side) => {
                entries
                    + side.index.capacity() * (core::mem::size_of::<Slot>() + 1)
                    + side.seqs.capacity() * core::mem::size_of::<u64>()
            }
            None => entries,
        }
    }
}
impl<E: Entry> OrderedTable<E> {
    pub(crate) fn len(&self) -> usize {
        self.live as usize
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

    #[inline]
    pub(crate) fn is_indexed(&self) -> bool {
        self.side
            .as_ref()
            .is_some_and(|side| !side.index.is_empty())
    }

    #[inline]
    pub(crate) fn needs_index(&self) -> bool {
        self.len() == SCAN_LIMIT && !self.is_indexed()
    }

    #[inline]
    pub(crate) fn scan(&self, same: impl Fn(Value) -> bool) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| !entry.key().is_empty() && same(entry.key()))
    }

    #[inline]
    pub(crate) fn probe(&self, hash: u32, same: impl Fn(Value) -> bool) -> Option<usize> {
        let index = &self.side.as_ref()?.index;
        let slot = index.find(spread(hash), |slot| {
            slot.hash == hash && same(self.entries[slot.at as usize].key())
        })?;
        Some(slot.at as usize)
    }

    pub(crate) fn build_index(&mut self, mut hash: impl FnMut(Value) -> u32) {
        let mut index = HashTable::with_capacity(SCAN_LIMIT + 1);
        for (at, entry) in self.entries.iter().enumerate() {
            if !entry.key().is_empty() {
                insert_slot(&mut index, hash(entry.key()), at);
            }
        }
        self.side.get_or_insert_default().index = index;
    }

    #[inline]
    pub(crate) fn update(&mut self, at: usize, entry: E) {
        self.entries[at].update(entry);
    }

    /// The caller has looked the key up, so it knows that it is absent and whether it needed
    /// a hash. An indexed table must always be given one.
    #[inline]
    pub(crate) fn push(&mut self, entry: E, hash: Option<u32>) {
        if let Some(hash) = hash
            && let Some(side) = &mut self.side
        {
            insert_slot(&mut side.index, hash, self.entries.len());
        }
        self.entries.push(entry);
        self.live += 1;
    }

    /// Returns whether other entries have moved.
    pub(crate) fn remove(&mut self, at: usize, hash: Option<u32>) -> bool {
        self.entries[at] = E::HOLE;
        self.live -= 1;
        if self.live == 0 {
            self.clear();
            return false;
        }
        if let Some(hash) = hash
            && let Some(side) = &mut self.side
            && let Ok(slot) = side
                .index
                .find_entry(spread(hash), |slot| slot.at as usize == at)
        {
            slot.remove();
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

    pub(crate) fn clear(&mut self) {
        self.base += self.entries.len() as u64;
        self.entries.clear();
        self.entries.shrink_to(2 * SCAN_LIMIT);
        self.live = 0;
        self.first = 0;
        self.side = None;
    }

    /// `cursor` is the lowest sequence number not visited yet, so a walk also meets the entries
    /// that are added behind it later, and survives removals, `clear` and compaction.
    pub(crate) fn next_live(&self, cursor: &mut u64) -> Option<E> {
        let start = self.position(*cursor);
        let rest = self.entries.get(start..)?;
        let skipped = rest.iter().position(|entry| !entry.key().is_empty())?;
        *cursor = self.seq(start + skipped) + 1;
        Some(rest[skipped])
    }

    fn seqs(&self) -> &[u64] {
        self.side.as_ref().map_or(&[], |side| &side.seqs)
    }

    fn seq(&self, at: usize) -> u64 {
        let listed = self.seqs().get(at).copied();
        listed.unwrap_or(self.base + at as u64)
    }

    fn position(&self, seq: u64) -> usize {
        let seqs = self.seqs();
        let at = if seq < self.base + seqs.len() as u64 {
            seqs.partition_point(|&listed| listed < seq)
        } else {
            (seq - self.base) as usize
        };
        at.max(self.first as usize)
    }

    fn compact(&mut self) {
        let mut moved = Vec::with_capacity(self.entries.len());
        let mut seqs = Vec::with_capacity(self.len());
        for (at, entry) in self.entries.iter().enumerate() {
            moved.push(seqs.len() as u32);
            if !entry.key().is_empty() {
                seqs.push(self.seq(at));
            }
        }
        self.base += (self.entries.len() - seqs.len()) as u64;
        self.first = 0;
        self.entries.retain(|entry| !entry.key().is_empty());
        let oversized = self.entries.capacity() > 4 * self.entries.len();
        if oversized {
            self.entries.shrink_to(2 * self.entries.len());
        }
        let mut index = self.side.take().map_or_else(HashTable::new, |s| s.index);
        if self.len() <= SCAN_LIMIT {
            index = HashTable::new();
        }
        for slot in index.iter_mut() {
            slot.at = moved[slot.at as usize];
        }
        if oversized {
            index.shrink_to(2 * self.len(), |slot| spread(slot.hash));
        }
        if seqs.first() == Some(&self.base) {
            seqs = Vec::new();
        }
        if !index.is_empty() || !seqs.is_empty() {
            self.side = Some(Box::new(Side { index, seqs }));
        }
    }
}

fn insert_slot(index: &mut HashTable<Slot>, hash: u32, at: usize) {
    let slot = Slot {
        hash,
        at: at as u32,
    };
    index.insert_unique(spread(hash), slot, |slot| spread(slot.hash));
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
        for key in 0..1000 {
            model.add(key);
            if key >= 8 {
                model.remove(key - 8);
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
        assert!(model.table.side.is_none());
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
    fn drained_tables_give_their_memory_back() {
        let mut model = Model::new(low_bits);
        for key in 0..10_000 {
            model.add(key);
        }
        for key in 5..10_000 {
            model.remove(key);
        }
        assert!(!model.table.is_indexed());
        assert!(model.table.entries.capacity() <= 64);
        assert_eq!(model.rest(&mut 0), [0, 1, 2, 3, 4]);
    }
}
