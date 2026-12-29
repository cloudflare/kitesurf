// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyed access to the `Map` and `Set` tables of a heap, by the payload index of their object.
//! `(Value, Value)` entries select a `Map` and `Value` entries a `Set`.

use crate::builtins::collections_ops::{
    hash_i32_value, hash_non_i32, hash_parts, hash_parts_with_seed, key_bits_eq,
    same_value_zero_parts,
};
use crate::heap::arena::BufferBytes;
use crate::heap::{Arena, Entry, ObjHeader, ObjectKind, OrderedTable, SlabClass};
use crate::shape::DictObject;
use crate::string::StringArena;
use crate::value::{CANON_NAN, ObjectId, ShapeId, Value};
use crate::vm::Vm;

#[inline]
fn locate_in<E: Entry>(
    table: &OrderedTable<E>,
    key: Value,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> (Option<usize>, Option<u32>) {
    if !table.is_indexed() {
        let at = table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints));
        return (at, None);
    }
    let hash = hash_parts(key, strings, bigints);
    let at = table.probe(hash, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    });
    (at, Some(hash))
}

/// Inserts `entry` into an already-indexed table using a caller-loaded hash seed.
/// Avoids repeating `is_indexed` checks and seed loads across bulk constructor loops.
#[inline(always)]
pub(super) fn store_indexed_with_seed<E: Entry>(
    table: &mut OrderedTable<E>,
    entry: E,
    seed: u64,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> Option<usize> {
    let key = entry.key();
    let hash = hash_parts_with_seed(seed, key, strings, bigints);
    match table.probe_update_or_empty(hash, entry, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    }) {
        Ok(at) => entry.update_writes_gc_ref().then_some(at),
        Err(empty_bucket) => {
            let end = table
                .try_push_indexed_at(entry, hash, empty_bucket)
                .unwrap_or_else(|| table.push_indexed_grow(entry, hash, empty_bucket));
            entry.has_gc_ref().then_some(end)
        }
    }
}

/// Inserts or updates `entry` inside an already-borrowed table without re-indexing the arena.
/// Returns the entry slot only when a GC-managed reference was written there.
#[inline]
pub(super) fn store_in_table<E: Entry>(
    table: &mut OrderedTable<E>,
    entry: E,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> Option<usize> {
    if table.is_indexed() {
        let seed = strings.seed();
        return store_indexed_with_seed(table, entry, seed, strings, bigints);
    }
    let key = entry.key();
    if let Some(at) = table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints)) {
        table.update(at, entry);
        return entry.update_writes_gc_ref().then_some(at);
    }
    let hash = if table.needs_index() {
        let seed = strings.seed();
        table.build_index(|stored| hash_parts_with_seed(seed, stored, strings, bigints));
        Some(hash_parts_with_seed(seed, key, strings, bigints))
    } else {
        None
    };
    let end = table.entries().len();
    table.push(entry, hash);
    entry.has_gc_ref().then_some(end)
}

pub(crate) fn lookup<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> Option<E> {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let table = arena.get_raw(payload)?;
    let (at, _) = locate_in(table, key, strings, bigints);
    table.get(at?)
}

#[inline(always)]
pub(crate) fn map_get(vm: &mut Vm, payload: u32, key: Value) -> Value {
    let (arena, strings, bigints) = <(Value, Value) as Entry>::split_mut(&mut vm.heap);
    let Some(table) = arena.get_raw(payload) else {
        return Value::UNDEFINED;
    };
    if !table.is_indexed() {
        return map_get_scan(table, key, strings, bigints);
    }
    if key.is_i32() {
        let hash = hash_i32_value(strings.seed(), key);
        return match table.probe_entry(hash, |stored| key_bits_eq(stored, key)) {
            Some((_, value)) => value,
            None => Value::UNDEFINED,
        };
    }
    let hash = hash_non_i32(key, strings, bigints);
    match table.probe_entry(hash, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    }) {
        Some((_, value)) => value,
        None => Value::UNDEFINED,
    }
}

#[inline(always)]
fn is_bit_exact_key(key: Value) -> bool {
    key.is_i32() || key.is_object() || key.is_symbol()
}

#[inline(never)]
fn map_get_scan(
    table: &OrderedTable<(Value, Value)>,
    key: Value,
    strings: &StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> Value {
    let found = if is_bit_exact_key(key) {
        table.scan(|stored| key_bits_eq(stored, key))
    } else {
        table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
    };
    match found {
        Some(at) => table.entries()[at].1,
        None => Value::UNDEFINED,
    }
}

#[inline(always)]
fn has_in<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> bool {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let Some(table) = arena.get_raw(payload) else {
        return false;
    };
    if !table.is_indexed() {
        return scan_has(table, key, strings, bigints);
    }
    if key.is_i32() {
        let hash = hash_i32_value(strings.seed(), key);
        return table
            .probe(hash, |stored| key_bits_eq(stored, key))
            .is_some();
    }
    let hash = hash_non_i32(key, strings, bigints);
    table
        .probe(hash, |stored| {
            same_value_zero_parts(stored, key, strings, bigints)
        })
        .is_some()
}

#[inline(never)]
fn scan_has<E: Entry>(
    table: &OrderedTable<E>,
    key: Value,
    strings: &StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> bool {
    if is_bit_exact_key(key) {
        table.scan(|stored| key_bits_eq(stored, key)).is_some()
    } else {
        table
            .scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
            .is_some()
    }
}

#[inline(always)]
pub(crate) fn map_has(vm: &mut Vm, payload: u32, key: Value) -> bool {
    has_in::<(Value, Value)>(vm, payload, key)
}

#[inline(always)]
pub(crate) fn set_has(vm: &mut Vm, payload: u32, key: Value) -> bool {
    has_in::<Value>(vm, payload, key)
}

/// Handles stores into small unindexed tables out of line without returning an `sret` enum.
/// Keeps `map_store_obj` and `set_add_obj` free of a shadow stack frame on the indexed path.
#[inline(never)]
fn store_small_payload<E: Entry>(
    arena: &mut Arena<OrderedTable<E>>,
    payload: u32,
    entry: E,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) {
    let Some(table) = arena.slot_mut(payload) else {
        return;
    };
    let key = entry.key();
    let existing = if is_bit_exact_key(key) {
        table.scan(|stored| key_bits_eq(stored, key))
    } else {
        table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
    };
    if let Some(at) = existing {
        table.update(at, entry);
        if entry.update_writes_gc_ref() {
            arena.note_write_at(payload, at);
        }
        return;
    }
    if let Some(end) = table.try_push_small(entry) {
        if entry.has_gc_ref() {
            arena.note_write_at(payload, end);
        }
        return;
    }
    store_small_grow(arena, payload, entry, strings, bigints);
}

#[cold]
#[inline(never)]
fn store_f64_indexed<E: Entry>(
    arena: &mut Arena<OrderedTable<E>>,
    payload: u32,
    raw_entry: E,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) {
    let Some(table) = arena.slot_mut(payload) else {
        return;
    };
    let key = canonical_f64_key(raw_entry.key());
    let entry = raw_entry.with_key(key);
    let hash = hash_parts(key, strings, bigints);
    let empty_bucket = match table.probe_update_or_empty(hash, entry, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    }) {
        Ok(at) if entry.update_writes_gc_ref() => {
            arena.note_write_at(payload, at);
            return;
        }
        Ok(_) => return,
        Err(bucket) => bucket,
    };
    let Some(end) = table.try_push_indexed_at(entry, hash, empty_bucket) else {
        store_indexed_grow(arena, payload, entry, hash, empty_bucket);
        return;
    };
    if entry.has_gc_ref() {
        arena.note_write_at(payload, end);
    }
}

#[cold]
#[inline(never)]
fn store_small_grow<E: Entry>(
    arena: &mut Arena<OrderedTable<E>>,
    payload: u32,
    entry: E,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) {
    let write_at = arena.mutate_bytes(payload, |table| {
        let before = table.buffer_bytes();
        let hash = if table.needs_index() {
            let seed = strings.seed();
            table.build_index(|stored| hash_parts_with_seed(seed, stored, strings, bigints));
            Some(hash_parts_with_seed(seed, entry.key(), strings, bigints))
        } else {
            None
        };
        let end = table.entries().len();
        table.push(entry, hash);
        let after = table.buffer_bytes();
        (entry.has_gc_ref().then_some(end), Some((before, after)))
    });
    if let Some(Some(at)) = write_at {
        arena.note_write_at(payload, at);
    }
}

#[cold]
#[inline(never)]
fn store_indexed_grow<E: Entry>(
    arena: &mut Arena<OrderedTable<E>>,
    payload: u32,
    entry: E,
    hash: u32,
    empty_bucket: usize,
) {
    let write_at = arena.mutate_bytes(payload, |table| {
        let before = table.buffer_bytes();
        let end = table.push_indexed_grow(entry, hash, empty_bucket);
        let after = table.buffer_bytes();
        (entry.has_gc_ref().then_some(end), Some((before, after)))
    });
    if let Some(Some(at)) = write_at {
        arena.note_write_at(payload, at);
    }
}

#[inline(always)]
fn store_payload<E: Entry>(vm: &mut Vm, payload: u32, raw_entry: E) {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let Some(table) = arena.slot_mut(payload) else {
        return;
    };
    let key = raw_entry.key();
    if !table.is_indexed() {
        let entry = raw_entry.with_key(canonical_key(key));
        store_small_payload(arena, payload, entry, strings, bigints);
        return;
    }
    if key.is_i32() {
        let hash = hash_i32_value(strings.seed(), key);
        let empty_bucket =
            match table.probe_update_or_empty(hash, raw_entry, |stored| key_bits_eq(stored, key)) {
                Ok(at) if raw_entry.update_writes_gc_ref() => {
                    arena.note_write_at(payload, at);
                    return;
                }
                Ok(_) => return,
                Err(bucket) => bucket,
            };
        let Some(end) = table.try_push_indexed_at(raw_entry, hash, empty_bucket) else {
            store_indexed_grow(arena, payload, raw_entry, hash, empty_bucket);
            return;
        };
        if raw_entry.update_writes_gc_ref() {
            arena.note_write_at(payload, end);
        }
        return;
    }
    if key.is_f64() {
        store_f64_indexed(arena, payload, raw_entry, strings, bigints);
        return;
    }
    let hash = hash_non_i32(key, strings, bigints);
    let empty_bucket = match table.probe_update_or_empty(hash, raw_entry, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    }) {
        Ok(at) if raw_entry.update_writes_gc_ref() => {
            arena.note_write_at(payload, at);
            return;
        }
        Ok(_) => return,
        Err(bucket) => bucket,
    };
    let Some(end) = table.try_push_indexed_at(raw_entry, hash, empty_bucket) else {
        store_indexed_grow(arena, payload, raw_entry, hash, empty_bucket);
        return;
    };
    if raw_entry.has_gc_ref() {
        arena.note_write_at(payload, end);
    }
}

pub(super) fn remove<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> bool {
    if payload == 0 {
        return false;
    }
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let removed = arena.mutate_bytes(payload, |table| {
        let (at, bucket_idx) = if !table.is_indexed() {
            let found = if is_bit_exact_key(key) {
                table.scan(|stored| key_bits_eq(stored, key))
            } else {
                table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
            };
            let Some(at) = found else {
                return (None, None);
            };
            (at, None)
        } else {
            let hash = hash_parts(key, strings, bigints);
            let Some((bucket_idx, at)) = table.probe_bucket(hash, |stored| {
                same_value_zero_parts(stored, key, strings, bigints)
            }) else {
                return (None, None);
            };
            (at, Some(bucket_idx))
        };
        let (compacted, delta) = table.remove_at_with_bytes(at, bucket_idx);
        (Some(compacted), delta)
    });
    match removed {
        Some(Some(true)) => {
            arena.note_write(payload);
            true
        }
        Some(Some(false)) => true,
        _ => false,
    }
}

pub(crate) fn map_delete(vm: &mut Vm, payload: u32, key: Value) -> bool {
    remove::<(Value, Value)>(vm, payload, key)
}

pub(crate) fn set_delete(vm: &mut Vm, payload: u32, key: Value) -> bool {
    remove::<Value>(vm, payload, key)
}

#[cold]
#[inline(never)]
fn canonical_f64_key(key: Value) -> Value {
    let number = key.as_f64_unchecked();
    let int = number as i32;
    if f64::from(int) == number {
        Value::from_i32(int)
    } else if number.is_nan() {
        Value::from_bits(CANON_NAN)
    } else {
        key
    }
}

/// Normalizes integer-valued doubles (including `-0.0`) to `i32` before storing them.
/// Lets `OrderedTable` lookups with `i32` keys compare bit patterns directly.
#[inline(always)]
pub(super) fn canonical_key(key: Value) -> Value {
    if key.is_f64() {
        canonical_f64_key(key)
    } else {
        key
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn init_and_store<E: Entry>(vm: &mut Vm, id: ObjectId, entry: E) {
    let mut header = vm.heap.header(id);
    let current = header.payload as u32;
    if current != 0 {
        store_payload(vm, current, entry);
        return;
    }
    let raw = E::arena_mut(&mut vm.heap).alloc_raw(OrderedTable::with_first(entry));
    header.payload = u64::from(raw);
    vm.heap.set_header(id, &header);
    vm.heap.notice_buffers();
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn ensure_slot<E: Entry>(vm: &mut Vm, id: ObjectId) -> u32 {
    let mut header = vm.heap.header(id);
    let current = header.payload as u32;
    if current != 0 {
        return current;
    }
    let raw = E::arena_mut(&mut vm.heap).alloc_raw(OrderedTable::default());
    header.payload = u64::from(raw);
    vm.heap.set_header(id, &header);
    vm.heap.notice_buffers();
    raw
}

#[cfg(test)]
pub(crate) fn map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    store_payload(vm, payload, (key, value));
}

#[cfg(test)]
pub(crate) fn set_add_value(vm: &mut Vm, payload: u32, value: Value) {
    store_payload(vm, payload, value);
}

#[inline(never)]
pub(crate) fn map_store_obj(vm: &mut Vm, id: ObjectId, payload: u32, key: Value, value: Value) {
    if payload == 0 {
        init_and_store(vm, id, (canonical_key(key), value));
        return;
    }
    store_payload(vm, payload, (key, value));
}

#[inline(never)]
pub(crate) fn set_add_obj(vm: &mut Vm, id: ObjectId, payload: u32, value: Value) {
    if payload == 0 {
        init_and_store(vm, id, canonical_key(value));
        return;
    }
    store_payload(vm, payload, value);
}

pub(super) fn clear<E: Entry>(vm: &mut Vm, payload: u32) {
    if payload == 0 {
        return;
    }
    E::arena_mut(&mut vm.heap).mutate_bytes(payload, |table| {
        if table.clear_if_small_unchanged() {
            return ((), None);
        }
        let before = table.buffer_bytes();
        table.clear();
        let after = table.buffer_bytes();
        ((), Some((before, after)))
    });
}

pub(crate) fn map_clear(vm: &mut Vm, payload: u32) {
    clear::<(Value, Value)>(vm, payload);
}

pub(crate) fn set_clear(vm: &mut Vm, payload: u32) {
    clear::<Value>(vm, payload);
}

pub(super) fn size<E: Entry>(vm: &Vm, payload: u32) -> usize {
    let table = E::arena(&vm.heap).get_raw(payload);
    table.map_or(0, |table| table.len())
}

/// The cursor stays valid while script runs between two calls, because it names the next entry
/// by its insertion number and not by a position that a compaction could move.
pub(crate) fn next_entry<E: Entry>(vm: &mut Vm, payload: u32, cursor: &mut u64) -> Option<E> {
    E::arena_mut(&mut vm.heap)
        .slot_mut(payload)?
        .next_live_iterated(cursor)
}

fn collection_iterator_at(
    vm: &mut Vm,
    target: Value,
    cursor: u64,
    proto: Option<ObjectId>,
    kind: u32,
) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.aux = vm.heap.dicts.alloc_raw(DictObject::new());
    header.proto = proto;
    header.aux_u32 = kind;
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.set_inline_value(id, 0, target);
    vm.heap
        .set_inline_value(id, 1, Value::from_number(cursor as f64));
    Value::from_object(id)
}

/// Creates a `Set` values iterator already positioned at `cursor`.
/// Used when a loop over a `Set` exits early after a `return` method was added.
pub(crate) fn set_iterator_at(vm: &mut Vm, target: Value, cursor: u64) -> Value {
    collection_iterator_at(
        vm,
        target,
        cursor,
        vm.intrinsics.set_iterator.proto,
        super::weak::SET_VALUES,
    )
}

pub(crate) fn map_iterator_at_kind(vm: &mut Vm, target: Value, cursor: u64, kind: u32) -> Value {
    collection_iterator_at(vm, target, cursor, vm.intrinsics.map_iterator.proto, kind)
}

pub(crate) fn set_iterator_at_kind(vm: &mut Vm, target: Value, cursor: u64, kind: u32) -> Value {
    collection_iterator_at(vm, target, cursor, vm.intrinsics.set_iterator.proto, kind)
}

/// Advances a `Map.prototype.entries()` iterator into `(key, value)` without an array.
/// Returns `None` for any other receiver, or `Some(None)` once the iterator is exhausted.
#[inline(never)]
pub(crate) fn map_entries_pair_step(
    vm: &mut Vm,
    iterator: Value,
) -> Option<Option<(Value, Value)>> {
    let id = iterator.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.aux_u32 != super::weak::MAP_ENTRIES {
        return None;
    }
    let Some(position) = vm.heap.inline_value(id, 1).as_f64() else {
        return Some(None);
    };
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let payload = vm.heap.header(target).payload as u32;
    let mut cursor = position as u64;
    let pair = next_entry(vm, payload, &mut cursor);
    let next = pair.map_or(Value::UNDEFINED, |_| Value::from_number(cursor as f64));
    vm.heap.set_inline_value(id, 1, next);
    Some(pair)
}
