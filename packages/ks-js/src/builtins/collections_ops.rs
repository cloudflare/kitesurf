// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Insertion-ordered `Map`/`Set` kernels with SameValueZero hashing, live
//! cursors, tombstone compaction, and pure ES2025 Set algebra helpers.

use core::hash::{Hash, Hasher};

use hashbrown::HashTable;
use rustc_hash::FxHasher;

use crate::heap::Heap;
use crate::string::{StringArena, StringKind};
use crate::value::{BigIntId, CANON_NAN, StringId, Value};

const FNV_OFFSET: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

const DOMAIN_NUMBER: u8 = 1;
const DOMAIN_STRING: u8 = 2;
const DOMAIN_BIGINT: u8 = 3;
const DOMAIN_RAW: u8 = 4;

const STATIC_LAST_ID: u32 = StringId::FIRST_DYNAMIC - 1;

/// Returns the content hash of `value` under SameValueZero equality.
pub fn hash_value(value: Value, heap: &Heap) -> u64 {
    let mut hasher = FxHasher::default();
    if value.is_number() {
        hasher.write_u8(DOMAIN_NUMBER);
        hasher.write_u64(number_bits(value));
    } else if let Some(id) = value.as_string() {
        hasher.write_u8(DOMAIN_STRING);
        hasher.write_u32(string_hash(heap, id));
    } else if let Some(id) = value.as_bigint() {
        hasher.write_u8(DOMAIN_BIGINT);
        hash_bigint(&mut hasher, heap, id);
    } else {
        hasher.write_u8(DOMAIN_RAW);
        hasher.write_u64(value.to_bits());
    }
    hasher.finish()
}

/// Compares `left` and `right` with ECMAScript `SameValueZero`.
pub fn same_value_zero(left: Value, right: Value, heap: &Heap) -> bool {
    if left.to_bits() == right.to_bits() {
        return true;
    }
    if Value::both_number(left, right) {
        return Value::same_value_zero(left, right);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return string_eq(heap, a, b);
    }
    if let (Some(a), Some(b)) = (left.as_bigint(), right.as_bigint()) {
        return bigint_eq(heap, a, b);
    }
    false
}

fn number_bits(value: Value) -> u64 {
    let number = value.as_f64().unwrap_or(f64::NAN);
    if number.is_nan() {
        return CANON_NAN;
    }
    if number == 0.0 {
        return 0;
    }
    number.to_bits()
}

fn hash_bigint(hasher: &mut FxHasher, heap: &Heap, id: BigIntId) {
    match heap.bigint(id) {
        Some(value) => value.hash(hasher),
        None => hasher.write_u32(id.raw()),
    }
}

fn bigint_eq(heap: &Heap, left: BigIntId, right: BigIntId) -> bool {
    match (heap.bigint(left), heap.bigint(right)) {
        (Some(a), Some(b)) => a == b,
        _ => left == right,
    }
}

fn string_eq(heap: &Heap, left: StringId, right: StringId) -> bool {
    if left == right {
        return true;
    }
    let strings = &heap.strings;
    let len = strings.len(left);
    if len != strings.len(right) {
        return false;
    }
    if len == 0 {
        return true;
    }
    if !left.is_gc_managed() || !right.is_gc_managed() {
        return strings.code_units(left) == strings.code_units(right);
    }
    let Some(left_data) = strings.get(left) else {
        return false;
    };
    let Some(right_data) = strings.get(right) else {
        return false;
    };
    match (&left_data.kind, &right_data.kind) {
        (StringKind::Latin1(a), StringKind::Latin1(b)) => a == b,
        (StringKind::Utf16(a), StringKind::Utf16(b)) => a == b,
        (StringKind::Latin1(a), StringKind::Utf16(b)) => latin1_eq_utf16(a, b),
        (StringKind::Utf16(a), StringKind::Latin1(b)) => latin1_eq_utf16(b, a),
        _ => strings.code_units(left) == strings.code_units(right),
    }
}

fn latin1_eq_utf16(latin: &[u8], utf16: &[u16]) -> bool {
    latin.len() == utf16.len()
        && latin
            .iter()
            .zip(utf16)
            .all(|(&byte, &unit)| u16::from(byte) == unit)
}

fn string_hash(heap: &Heap, id: StringId) -> u32 {
    if !id.is_gc_managed() {
        return static_hash(id);
    }
    let strings = &heap.strings;
    if let Some(data) = strings.get(id)
        && data.hash != 0
    {
        return data.hash;
    }
    dynamic_hash(strings, id)
}

fn static_hash(id: StringId) -> u32 {
    let hash = static_unit(id).map_or(FNV_OFFSET, |unit| fnv_step(FNV_OFFSET, unit));
    finish_hash(hash)
}

fn static_unit(id: StringId) -> Option<u16> {
    if id.0 == 0 || id.0 > STATIC_LAST_ID {
        return None;
    }
    Some((id.0 - 1) as u16)
}

fn finish_hash(hash: u32) -> u32 {
    if hash == 0 { 1 } else { hash }
}

fn fnv_step(mut hash: u32, unit: u16) -> u32 {
    hash ^= u32::from(unit & 0xFF);
    hash = hash.wrapping_mul(FNV_PRIME);
    hash ^= u32::from(unit >> 8);
    hash.wrapping_mul(FNV_PRIME)
}

#[derive(Clone, Copy, Debug)]
enum HashTask {
    Whole(StringId),
    Range(StringId, u32, u32),
}

fn dynamic_hash(strings: &StringArena, id: StringId) -> u32 {
    let mut hash = FNV_OFFSET;
    let mut stack = vec![HashTask::Whole(id)];
    while let Some(task) = stack.pop() {
        hash = match task {
            HashTask::Whole(id) => fold_whole(strings, id, hash, &mut stack),
            HashTask::Range(id, start, len) => fold_range(strings, id, start, len, hash),
        };
    }
    finish_hash(hash)
}

fn fold_whole(strings: &StringArena, id: StringId, hash: u32, stack: &mut Vec<HashTask>) -> u32 {
    if !id.is_gc_managed() {
        return static_unit(id).map_or(hash, |unit| fnv_step(hash, unit));
    }
    let Some(data) = strings.get(id) else {
        return hash;
    };
    match &data.kind {
        StringKind::Latin1(bytes) => hash_latin1(hash, bytes),
        StringKind::Utf16(units) => hash_units(hash, units),
        StringKind::Slice { parent, start, len } => {
            stack.push(HashTask::Range(*parent, *start, *len));
            hash
        }
        StringKind::Rope { left, right, .. } => {
            stack.push(HashTask::Whole(*right));
            stack.push(HashTask::Whole(*left));
            hash
        }
    }
}

fn fold_range(strings: &StringArena, id: StringId, start: u32, len: u32, hash: u32) -> u32 {
    if !id.is_gc_managed() {
        if start != 0 || len == 0 {
            return hash;
        }
        return static_unit(id).map_or(hash, |unit| fnv_step(hash, unit));
    }
    let Some(data) = strings.get(id) else {
        return hash;
    };
    match &data.kind {
        StringKind::Latin1(bytes) => hash_latin1_range(hash, bytes, start, len),
        StringKind::Utf16(units) => hash_units_range(hash, units, start, len),
        _ => {
            let units = strings.code_units(id);
            hash_units_range(hash, &units, start, len)
        }
    }
}

fn clipped_range(total: usize, start: u32, len: u32) -> core::ops::Range<usize> {
    let begin = (start as usize).min(total);
    let end = begin.saturating_add(len as usize).min(total);
    begin..end
}

fn hash_latin1(mut hash: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        hash = fnv_step(hash, u16::from(byte));
    }
    hash
}

fn hash_units(mut hash: u32, units: &[u16]) -> u32 {
    for &unit in units {
        hash = fnv_step(hash, unit);
    }
    hash
}

fn hash_latin1_range(hash: u32, bytes: &[u8], start: u32, len: u32) -> u32 {
    let range = clipped_range(bytes.len(), start, len);
    hash_latin1(hash, &bytes[range])
}

fn hash_units_range(hash: u32, units: &[u16], start: u32, len: u32) -> u32 {
    let range = clipped_range(units.len(), start, len);
    hash_units(hash, &units[range])
}

#[derive(Clone, Copy, Debug)]
struct Slot<T: Copy> {
    seq: u64,
    hash: u64,
    key: Value,
    payload: Option<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StoreCursor {
    epoch: u64,
    next_seq: u64,
}

#[derive(Clone, Debug)]
struct OrderedStore<T: Copy> {
    slots: Vec<Slot<T>>,
    index: HashTable<u32>,
    live: usize,
    tombstones: usize,
    next_seq: u64,
    epoch: u64,
}

impl<T: Copy> Default for OrderedStore<T> {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl<T: Copy> OrderedStore<T> {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
            index: HashTable::with_capacity(capacity),
            live: 0,
            tombstones: 0,
            next_seq: 0,
            epoch: 0,
        }
    }

    fn size(&self) -> usize {
        self.live
    }

    fn is_empty(&self) -> bool {
        self.live == 0
    }

    fn get(&self, key: Value, hash: u64, heap: &Heap) -> Option<T> {
        let slot = self.find_slot(key, hash, heap)?;
        self.slots[slot as usize].payload
    }

    fn contains(&self, key: Value, hash: u64, heap: &Heap) -> bool {
        self.find_slot(key, hash, heap).is_some()
    }

    fn insert(&mut self, key: Value, payload: T, hash: u64, heap: &Heap) -> Option<T> {
        if let Some(slot) = self.find_slot(key, hash, heap) {
            return self.slots[slot as usize].payload.replace(payload);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.slots.push(Slot {
            seq,
            hash,
            key,
            payload: Some(payload),
        });
        let slot = (self.slots.len() - 1) as u32;
        self.live += 1;
        Self::table_insert(&mut self.index, &self.slots, hash, slot);
        None
    }

    fn remove(&mut self, key: Value, hash: u64, heap: &Heap) -> Option<T> {
        let slot = self.find_slot(key, hash, heap)?;
        let stored_hash = self.slots[slot as usize].hash;
        if let Ok(entry) = self.index.find_entry(stored_hash, |&idx| idx == slot) {
            let _ = entry.remove();
        }
        let payload = self.slots[slot as usize].payload.take()?;
        self.live -= 1;
        self.tombstones += 1;
        self.compact_if_needed();
        Some(payload)
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.index.clear();
        self.live = 0;
        self.tombstones = 0;
        self.next_seq = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn iter(&self) -> impl Iterator<Item = (Value, T)> + '_ {
        self.slots
            .iter()
            .filter_map(|slot| slot.payload.map(|payload| (slot.key, payload)))
    }

    fn cursor_state(&self) -> StoreCursor {
        StoreCursor {
            epoch: self.epoch,
            next_seq: 0,
        }
    }

    fn next_with(&self, cursor: &mut StoreCursor) -> Option<(Value, T)> {
        if cursor.epoch != self.epoch {
            return None;
        }
        let start = self
            .slots
            .partition_point(|slot| slot.seq < cursor.next_seq);
        for slot in &self.slots[start..] {
            if let Some(payload) = slot.payload {
                cursor.next_seq = slot.seq + 1;
                return Some((slot.key, payload));
            }
        }
        cursor.next_seq = self.next_seq;
        None
    }

    fn find_slot(&self, key: Value, hash: u64, heap: &Heap) -> Option<u32> {
        self.index
            .find(hash, |&slot| {
                self.slot_key(slot)
                    .is_some_and(|stored| same_value_zero(stored, key, heap))
            })
            .copied()
    }

    fn slot_key(&self, slot: u32) -> Option<Value> {
        self.slots.get(slot as usize).map(|entry| entry.key)
    }

    fn compact_if_needed(&mut self) {
        if self.tombstones <= self.live {
            return;
        }
        self.slots.retain(|slot| slot.payload.is_some());
        self.tombstones = 0;
        self.rebuild_index();
    }

    fn rebuild_index(&mut self) {
        let mut table = HashTable::with_capacity(self.slots.len());
        let slots = &self.slots;
        for (offset, slot) in slots.iter().enumerate() {
            Self::table_insert(&mut table, slots, slot.hash, offset as u32);
        }
        self.index = table;
    }

    fn table_insert(table: &mut HashTable<u32>, slots: &[Slot<T>], hash: u64, slot: u32) {
        table.insert_unique(hash, slot, |&idx| {
            slots.get(idx as usize).map_or(0, |entry| entry.hash)
        });
    }
}

/// Insertion-ordered JavaScript `Map` storage.
#[derive(Clone, Debug, Default)]
pub struct MapOps {
    store: OrderedStore<Value>,
}

impl MapOps {
    /// Creates an empty `Map`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of live entries.
    pub fn size(&self) -> usize {
        self.store.size()
    }

    /// Returns `true` when the map has no live entries.
    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }

    /// Returns the value stored for `key`.
    pub fn get(&self, key: Value, heap: &Heap) -> Option<Value> {
        let hash = hash_value(key, heap);
        self.store.get(key, hash, heap)
    }

    /// Returns `true` when `key` is present.
    pub fn has(&self, key: Value, heap: &Heap) -> bool {
        let hash = hash_value(key, heap);
        self.store.contains(key, hash, heap)
    }

    /// Inserts or updates `key`, returning the previous value when present.
    pub fn set(&mut self, key: Value, value: Value, heap: &Heap) -> Option<Value> {
        let hash = hash_value(key, heap);
        self.store.insert(key, value, hash, heap)
    }

    /// Removes `key`, returning `true` when it was present.
    pub fn delete(&mut self, key: Value, heap: &Heap) -> bool {
        let hash = hash_value(key, heap);
        self.store.remove(key, hash, heap).is_some()
    }

    /// Removes all entries.
    pub fn clear(&mut self) {
        self.store.clear();
    }

    /// Creates a live cursor positioned before the first entry.
    pub fn cursor(&self) -> MapCursor {
        MapCursor(self.store.cursor_state())
    }

    /// Returns the next live entry for `cursor`.
    pub fn next_entry(&self, cursor: &mut MapCursor) -> Option<(Value, Value)> {
        self.store.next_with(&mut cursor.0)
    }

    /// Iterates live entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (Value, Value)> + '_ {
        self.store.iter()
    }
}

/// Live iteration cursor for [`MapOps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapCursor(StoreCursor);

impl MapCursor {
    /// Advances the cursor and returns the next entry.
    pub fn next(&mut self, map: &MapOps) -> Option<(Value, Value)> {
        map.next_entry(self)
    }
}

/// Insertion-ordered JavaScript `Set` storage.
#[derive(Clone, Debug, Default)]
pub struct SetOps {
    store: OrderedStore<()>,
}

impl SetOps {
    /// Creates an empty `Set`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of live values.
    pub fn size(&self) -> usize {
        self.store.size()
    }

    /// Returns `true` when the set has no live values.
    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }

    /// Returns `true` when `value` is present.
    pub fn has(&self, value: Value, heap: &Heap) -> bool {
        let hash = hash_value(value, heap);
        self.store.contains(value, hash, heap)
    }

    /// Adds `value`, returning `true` when it was not already present.
    pub fn add(&mut self, value: Value, heap: &Heap) -> bool {
        let hash = hash_value(value, heap);
        self.store.insert(value, (), hash, heap).is_none()
    }

    /// Removes `value`, returning `true` when it was present.
    pub fn delete(&mut self, value: Value, heap: &Heap) -> bool {
        let hash = hash_value(value, heap);
        self.store.remove(value, hash, heap).is_some()
    }

    /// Removes all values.
    pub fn clear(&mut self) {
        self.store.clear();
    }

    /// Creates a live cursor positioned before the first value.
    pub fn cursor(&self) -> SetCursor {
        SetCursor(self.store.cursor_state())
    }

    /// Returns the next live value for `cursor`.
    pub fn next_value(&self, cursor: &mut SetCursor) -> Option<Value> {
        self.store.next_with(&mut cursor.0).map(|(key, ())| key)
    }

    /// Iterates live values in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        self.store.iter().map(|(key, ())| key)
    }

    /// Returns a new set containing values from both sets in insertion order.
    pub fn union(&self, other: &Self, heap: &Heap) -> Self {
        let mut result = Self::new();
        for value in self.iter().chain(other.iter()) {
            result.add(value, heap);
        }
        result
    }

    /// Returns a new set containing values present in both sets.
    pub fn intersection(&self, other: &Self, heap: &Heap) -> Self {
        let mut result = Self::new();
        for value in self.iter() {
            if other.has(value, heap) {
                result.add(value, heap);
            }
        }
        result
    }

    /// Returns a new set containing values in this set but not in `other`.
    pub fn difference(&self, other: &Self, heap: &Heap) -> Self {
        let mut result = Self::new();
        for value in self.iter() {
            if !other.has(value, heap) {
                result.add(value, heap);
            }
        }
        result
    }

    /// Returns a new set containing values in exactly one of the two sets.
    pub fn symmetric_difference(&self, other: &Self, heap: &Heap) -> Self {
        let mut result = Self::new();
        for value in self.iter() {
            if !other.has(value, heap) {
                result.add(value, heap);
            }
        }
        for value in other.iter() {
            if !self.has(value, heap) {
                result.add(value, heap);
            }
        }
        result
    }

    /// Returns `true` when every value in this set is present in `other`.
    pub fn is_subset_of(&self, other: &Self, heap: &Heap) -> bool {
        self.size() <= other.size() && self.iter().all(|value| other.has(value, heap))
    }

    /// Returns `true` when every value in `other` is present in this set.
    pub fn is_superset_of(&self, other: &Self, heap: &Heap) -> bool {
        other.is_subset_of(self, heap)
    }

    /// Returns `true` when the two sets share no values.
    pub fn is_disjoint_from(&self, other: &Self, heap: &Heap) -> bool {
        if self.size() <= other.size() {
            self.iter().all(|value| !other.has(value, heap))
        } else {
            other.iter().all(|value| !self.has(value, heap))
        }
    }
}

/// Live iteration cursor for [`SetOps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetCursor(StoreCursor);

impl SetCursor {
    /// Advances the cursor and returns the next value.
    pub fn next(&mut self, set: &SetOps) -> Option<Value> {
        set.next_value(self)
    }
}

#[cfg(test)]
mod tests {
    use num_bigint::BigInt;

    use super::*;
    use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};

    fn latin1_id(heap: &mut Heap, text: &str) -> Value {
        Value::from_string(heap.strings.intern_latin1(text.as_bytes()))
    }

    fn utf16_id(heap: &mut Heap, units: &[u16]) -> Value {
        Value::from_string(heap.strings.intern_utf16(units))
    }

    fn bigint_value(heap: &mut Heap, value: i64) -> Value {
        Value::from_bigint(heap.alloc_bigint(BigInt::from(value)))
    }

    fn object_value(heap: &mut Heap) -> Value {
        let id = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        Value::from_object(id)
    }

    fn int(value: i32) -> Value {
        Value::from_i32(value)
    }

    #[test]
    fn numbers_hash_and_compare_under_same_value_zero() {
        let heap = Heap::new();
        let int_zero = int(0);
        let pos_zero = Value::from_f64(0.0);
        let neg_zero = Value::from_f64(-0.0);
        let nan = Value::from_f64(f64::NAN);
        let int_one = int(1);
        let float_one = Value::from_f64(1.0);
        assert!(same_value_zero(int_zero, pos_zero, &heap));
        assert!(same_value_zero(pos_zero, neg_zero, &heap));
        assert_eq!(hash_value(int_zero, &heap), hash_value(pos_zero, &heap));
        assert_eq!(hash_value(pos_zero, &heap), hash_value(neg_zero, &heap));
        assert!(same_value_zero(nan, nan, &heap));
        assert_eq!(hash_value(nan, &heap), hash_value(nan, &heap));
        assert!(same_value_zero(int_one, float_one, &heap));
        assert_eq!(hash_value(int_one, &heap), hash_value(float_one, &heap));
        assert!(!same_value_zero(int_one, int(2), &heap));
    }

    #[test]
    fn strings_compare_by_content_and_match_arena_hashes() {
        let mut heap = Heap::new();
        let first = latin1_id(&mut heap, "hello");
        let second = latin1_id(&mut heap, "hello");
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        assert_eq!(hash_value(first, &heap), hash_value(second, &heap));
        let world = latin1_id(&mut heap, "world");
        assert!(!same_value_zero(first, world, &heap));
        let wide = utf16_id(&mut heap, &[0x61, 0x0100]);
        let wide_copy = utf16_id(&mut heap, &[0x61, 0x0100]);
        assert!(same_value_zero(wide, wide_copy, &heap));
        assert_eq!(hash_value(wide, &heap), hash_value(wide_copy, &heap));
        let static_a = Value::from_string(StringId(98));
        let base = heap.strings.intern_latin1(b"az");
        let dynamic_a = Value::from_string(heap.strings.slice(base, 0, 1));
        assert!(same_value_zero(static_a, dynamic_a, &heap));
        assert_eq!(hash_value(static_a, &heap), hash_value(dynamic_a, &heap));
    }

    #[test]
    fn composite_string_hashes_match_cached_arena_hashes() {
        let mut heap = Heap::new();
        let left = heap.strings.intern_latin1(b"alpha");
        let right = heap.strings.intern_utf16(&[0x0100, 0x0101]);
        let rope = heap.strings.rope(left, right);
        let slice = heap.strings.slice(rope, 2, 4);
        let ids = [StringId::EMPTY, StringId(98), left, right, rope, slice];
        for id in ids {
            let expected = heap.strings.hash_of(id);
            assert_ne!(expected, 0);
            assert_eq!(string_hash(&heap, id), expected);
            assert_eq!(string_hash(&heap, id), expected);
        }
        let wide = utf16_id(&mut heap, &[0x61, 0x0100]);
        let wide_id = wide.as_string().expect("string");
        assert_eq!(string_hash(&heap, wide_id), heap.strings.hash_of(wide_id));
    }

    #[test]
    fn bigints_objects_and_symbols_follow_same_value_zero() {
        let mut heap = Heap::new();
        let first = bigint_value(&mut heap, 42);
        let second = bigint_value(&mut heap, 42);
        let other = bigint_value(&mut heap, 43);
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        assert_eq!(hash_value(first, &heap), hash_value(second, &heap));
        assert!(!same_value_zero(first, other, &heap));
        let first_object = object_value(&mut heap);
        heap.roots.push(first_object);
        let second_object = object_value(&mut heap);
        heap.roots.pop();
        assert!(same_value_zero(first_object, first_object, &heap));
        assert!(!same_value_zero(first_object, second_object, &heap));
        assert_ne!(
            hash_value(first_object, &heap),
            hash_value(second_object, &heap)
        );
        let first_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        let second_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        assert!(same_value_zero(first_symbol, first_symbol, &heap));
        assert!(!same_value_zero(first_symbol, second_symbol, &heap));
        assert!(!same_value_zero(Value::TRUE, Value::FALSE, &heap));
    }

    #[test]
    fn map_preserves_insertion_order_across_updates_and_deletes() {
        let mut map = MapOps::new();
        let heap = Heap::new();
        let a = int(1);
        let b = int(2);
        let c = int(3);
        assert_eq!(map.set(a, int(10), &heap), None);
        assert_eq!(map.set(b, int(20), &heap), None);
        assert_eq!(map.set(c, int(30), &heap), None);
        assert_eq!(map.set(b, int(22), &heap), Some(int(20)));
        assert_eq!(map.size(), 3);
        assert_eq!(map.get(b, &heap), Some(int(22)));
        assert!(map.has(a, &heap));
        assert!(map.delete(b, &heap));
        assert!(!map.delete(b, &heap));
        assert_eq!(map.set(b, int(200), &heap), None);
        let collected: Vec<_> = map.iter().collect();
        assert_eq!(collected, vec![(a, int(10)), (c, int(30)), (b, int(200)),]);
        let mut cursor = map.cursor();
        assert_eq!(cursor.next(&map), Some((a, int(10))));
        assert_eq!(cursor.next(&map), Some((c, int(30))));
        assert_eq!(cursor.next(&map), Some((b, int(200))));
        assert_eq!(cursor.next(&map), None);
    }

    #[test]
    fn map_uses_same_value_zero_keys() {
        let mut heap = Heap::new();
        let mut map = MapOps::new();
        let neg_zero = Value::from_f64(-0.0);
        let pos_zero = Value::from_f64(0.0);
        assert_eq!(map.set(neg_zero, int(1), &heap), None);
        assert_eq!(map.set(pos_zero, int(2), &heap), Some(int(1)));
        assert_eq!(map.size(), 1);
        let nan = Value::from_f64(f64::NAN);
        assert_eq!(map.set(nan, int(3), &heap), None);
        assert_eq!(map.get(Value::from_f64(f64::NAN), &heap), Some(int(3)));
        let first = latin1_id(&mut heap, "key");
        let second = latin1_id(&mut heap, "key");
        assert_eq!(map.set(first, int(4), &heap), None);
        assert_eq!(map.set(second, int(5), &heap), Some(int(4)));
        assert_eq!(map.get(second, &heap), Some(int(5)));
        let big_left = bigint_value(&mut heap, 7);
        let big_right = bigint_value(&mut heap, 7);
        assert_eq!(map.set(big_left, int(6), &heap), None);
        assert_eq!(map.set(big_right, int(7), &heap), Some(int(6)));
        assert_eq!(map.size(), 4);
    }

    #[test]
    fn map_compacts_tombstones_and_keeps_lookups() {
        let mut map = MapOps::new();
        let heap = Heap::new();
        for index in 0..100 {
            map.set(int(index), int(index * 3), &heap);
        }
        for index in 0..60 {
            assert!(map.delete(int(index), &heap));
        }
        assert_eq!(map.size(), 40);
        assert_eq!(map.store.slots.len(), 49);
        assert_eq!(map.store.tombstones, 9);
        for index in 60..100 {
            assert_eq!(map.get(int(index), &heap), Some(int(index * 3)));
        }
        for index in 0..60 {
            assert!(!map.has(int(index), &heap));
        }
        assert_eq!(map.set(int(7), int(700), &heap), None);
        assert_eq!(map.get(int(7), &heap), Some(int(700)));
        let collected: Vec<_> = map
            .iter()
            .map(|(key, _)| key.as_i32().expect("integer key"))
            .collect();
        let mut expected: Vec<_> = (60..100).collect();
        expected.push(7);
        assert_eq!(collected, expected);
    }

    #[test]
    fn cursor_survives_live_mutation_and_compaction() {
        let mut map = MapOps::new();
        let heap = Heap::new();
        for index in 0..10 {
            map.set(int(index), int(index), &heap);
        }
        let mut cursor = map.cursor();
        assert_eq!(cursor.next(&map), Some((int(0), int(0))));
        assert_eq!(cursor.next(&map), Some((int(1), int(1))));
        for index in 2..8 {
            assert!(map.delete(int(index), &heap));
        }
        map.set(int(10), int(10), &heap);
        map.set(int(11), int(11), &heap);
        let mut seen = Vec::new();
        while let Some((key, _)) = cursor.next(&map) {
            seen.push(key.as_i32().expect("integer key"));
        }
        assert_eq!(seen, vec![8, 9, 10, 11]);
        assert!(map.store.tombstones <= map.store.slots.len() / 2);
    }

    #[test]
    fn clear_invalidates_old_cursors_and_resets_size() {
        let mut map = MapOps::new();
        let heap = Heap::new();
        map.set(int(1), int(2), &heap);
        let mut old_cursor = map.cursor();
        map.clear();
        assert_eq!(map.size(), 0);
        assert!(map.is_empty());
        map.set(int(3), int(4), &heap);
        assert_eq!(old_cursor.next(&map), None);
        let mut fresh_cursor = map.cursor();
        assert_eq!(fresh_cursor.next(&map), Some((int(3), int(4))));
    }

    #[test]
    fn set_inserts_dedupes_and_iterates_in_order() {
        let mut set = SetOps::new();
        let heap = Heap::new();
        assert!(set.add(int(1), &heap));
        assert!(!set.add(int(1), &heap));
        assert!(set.add(int(2), &heap));
        assert!(set.add(int(3), &heap));
        assert_eq!(set.size(), 3);
        assert!(set.has(int(2), &heap));
        assert!(set.delete(int(2), &heap));
        assert!(!set.delete(int(2), &heap));
        assert!(set.add(int(2), &heap));
        let values: Vec<_> = set.iter().map(|value| value.as_i32()).collect();
        assert_eq!(values, vec![Some(1), Some(3), Some(2)]);
        let mut cursor = set.cursor();
        assert_eq!(cursor.next(&set), Some(int(1)));
        assert_eq!(cursor.next(&set), Some(int(3)));
        assert_eq!(cursor.next(&set), Some(int(2)));
        assert_eq!(cursor.next(&set), None);
        set.clear();
        assert!(set.is_empty());
    }

    #[test]
    fn set_algebra_matches_es2025_order_and_membership() {
        let heap = Heap::new();
        let mut left = SetOps::new();
        let mut right = SetOps::new();
        for value in [1, 2, 3] {
            left.add(int(value), &heap);
        }
        for value in [3, 4, 5] {
            right.add(int(value), &heap);
        }
        let values = |set: &SetOps| -> Vec<i32> {
            set.iter()
                .map(|value| value.as_i32().expect("integer value"))
                .collect()
        };
        assert_eq!(values(&left.union(&right, &heap)), vec![1, 2, 3, 4, 5]);
        assert_eq!(values(&left.intersection(&right, &heap)), vec![3]);
        assert_eq!(values(&left.difference(&right, &heap)), vec![1, 2]);
        assert_eq!(
            values(&left.symmetric_difference(&right, &heap)),
            vec![1, 2, 4, 5]
        );
        assert!(left.is_subset_of(&left, &heap));
        assert!(!left.is_subset_of(&right, &heap));
        assert!(right.is_superset_of(&left.intersection(&right, &heap), &heap));
        assert!(!left.is_superset_of(&right, &heap));
        assert!(!left.is_disjoint_from(&right, &heap));
        let mut disjoint = SetOps::new();
        disjoint.add(int(99), &heap);
        assert!(left.is_disjoint_from(&disjoint, &heap));
        let empty = SetOps::new();
        assert!(empty.is_subset_of(&left, &heap));
        assert!(left.is_superset_of(&empty, &heap));
        assert!(left.is_disjoint_from(&empty, &heap));
    }

    #[test]
    fn set_algebra_uses_content_equality_for_strings() {
        let mut heap = Heap::new();
        let mut left = SetOps::new();
        let mut right = SetOps::new();
        let first = latin1_id(&mut heap, "shared");
        let second = latin1_id(&mut heap, "shared");
        assert_ne!(first.to_bits(), second.to_bits());
        left.add(first, &heap);
        left.add(latin1_id(&mut heap, "only-left"), &heap);
        right.add(second, &heap);
        right.add(latin1_id(&mut heap, "only-right"), &heap);
        let both = left.intersection(&right, &heap);
        assert_eq!(both.size(), 1);
        assert_eq!(both.iter().collect::<Vec<_>>(), vec![first]);
        assert!(left.is_subset_of(&left.union(&right, &heap), &heap));
        assert!(left.has(second, &heap));
        let symmetric = left.symmetric_difference(&right, &heap);
        assert_eq!(symmetric.size(), 2);
    }

    #[test]
    fn set_compacts_and_iterates_live_after_removal() {
        let mut set = SetOps::new();
        let heap = Heap::new();
        for value in 0..20 {
            assert!(set.add(int(value), &heap));
        }
        let mut cursor = set.cursor();
        assert_eq!(cursor.next(&set), Some(int(0)));
        for value in 1..12 {
            assert!(set.delete(int(value), &heap));
        }
        assert_eq!(set.size(), 9);
        assert_eq!(set.store.slots.len(), 9);
        let remaining: Vec<_> = {
            let mut values = Vec::new();
            while let Some(value) = cursor.next(&set) {
                values.push(value.as_i32().expect("integer"));
            }
            values
        };
        assert_eq!(remaining, vec![12, 13, 14, 15, 16, 17, 18, 19]);
    }
}
