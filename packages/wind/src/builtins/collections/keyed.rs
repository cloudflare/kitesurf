// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyed access to the `Map` and `Set` tables of a heap, by the payload index of their object.
//! `(Value, Value)` entries select a `Map` and `Value` entries a `Set`.

use crate::builtins::collections_ops::{hash_parts, same_value_zero_parts};
use crate::heap::arena::BufferBytes;
use crate::heap::{Arena, Entry, ObjHeader, ObjectKind, OrderedTable, SlabClass};
use crate::shape::DictObject;
use crate::string::StringArena;
use crate::value::{ObjectId, ShapeId, Value};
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

/// Inserts or updates `entry` inside an already-borrowed table without re-indexing the arena.
/// Returns the entry slot only when a GC-managed reference was written there.
#[inline]
pub(super) fn store_in_table<E: Entry>(
    table: &mut OrderedTable<E>,
    entry: E,
    strings: &mut StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> Option<usize> {
    let key = entry.key();
    let (at, mut hash) = locate_in(table, key, strings, bigints);
    if let Some(at) = at {
        table.update(at, entry);
        return entry.update_writes_gc_ref().then_some(at);
    }
    if table.needs_index() {
        table.build_index(|stored| hash_parts(stored, strings, bigints));
        hash = Some(hash_parts(key, strings, bigints));
    }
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

pub(crate) fn map_get(vm: &mut Vm, payload: u32, key: Value) -> Value {
    let (arena, strings, bigints) = <(Value, Value) as Entry>::split_mut(&mut vm.heap);
    let Some(table) = arena.get_raw(payload) else {
        return Value::UNDEFINED;
    };
    if !table.is_indexed() {
        return map_get_scan(table, key, strings, bigints);
    }
    let hash = hash_parts(key, strings, bigints);
    match table.probe_entry(hash, |stored| {
        same_value_zero_parts(stored, key, strings, bigints)
    }) {
        Some((_, value)) => value,
        None => Value::UNDEFINED,
    }
}

#[cold]
#[inline(never)]
fn map_get_scan(
    table: &OrderedTable<(Value, Value)>,
    key: Value,
    strings: &StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> Value {
    match table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints)) {
        Some(at) => table.entries()[at].1,
        None => Value::UNDEFINED,
    }
}

fn has_in<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> bool {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let Some(table) = arena.get_raw(payload) else {
        return false;
    };
    if !table.is_indexed() {
        return scan_has(table, key, strings, bigints);
    }
    let hash = hash_parts(key, strings, bigints);
    table
        .probe(hash, |stored| {
            same_value_zero_parts(stored, key, strings, bigints)
        })
        .is_some()
}

#[cold]
#[inline(never)]
fn scan_has<E: Entry>(
    table: &OrderedTable<E>,
    key: Value,
    strings: &StringArena,
    bigints: &Arena<crate::bigint::BigInt>,
) -> bool {
    table
        .scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
        .is_some()
}

pub(crate) fn map_has(vm: &mut Vm, payload: u32, key: Value) -> bool {
    has_in::<(Value, Value)>(vm, payload, key)
}

pub(crate) fn set_has(vm: &mut Vm, payload: u32, key: Value) -> bool {
    has_in::<Value>(vm, payload, key)
}

#[cold]
#[inline(never)]
fn store_insert_slow<E: Entry>(vm: &mut Vm, payload: u32, entry: E, known_hash: Option<u32>) {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let write_at = arena.mutate_bytes(payload, |table| {
        let key = entry.key();
        let hash = match known_hash {
            None => {
                let at = table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints));
                if let Some(at) = at {
                    table.update(at, entry);
                    return (entry.update_writes_gc_ref().then_some(at), None);
                }
                let before = table.buffer_bytes();
                let mut hash = None;
                if table.needs_index() {
                    table.build_index(|stored| hash_parts(stored, strings, bigints));
                    hash = Some(hash_parts(key, strings, bigints));
                }
                let end = table.entries().len();
                table.push(entry, hash);
                let after = table.buffer_bytes();
                return (entry.has_gc_ref().then_some(end), Some((before, after)));
            }
            Some(hash) => hash,
        };
        let before = table.buffer_bytes();
        let end = table.entries().len();
        table.push(entry, Some(hash));
        let after = table.buffer_bytes();
        (entry.has_gc_ref().then_some(end), Some((before, after)))
    });
    if let Some(Some(at)) = write_at {
        arena.note_write_at(payload, at);
    }
}

pub(super) fn remove<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> bool {
    let (arena, strings, bigints) = E::split_mut(&mut vm.heap);
    let compacted = {
        let Some(mut table) = arena.get_raw_mut_removing(payload) else {
            return false;
        };
        let (Some(at), hash) = locate_in(&table, key, strings, bigints) else {
            return false;
        };
        table.remove(at, hash)
    };
    if compacted {
        arena.note_write(payload);
    }
    true
}

#[inline(always)]
pub(super) fn canonical_key(key: Value) -> Value {
    if key.to_bits() == (-0.0_f64).to_bits() {
        Value::ZERO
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
        store_insert_slow(vm, current, entry, None);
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
    let key = canonical_key(key);
    let (arena, strings, bigints) = <(Value, Value) as Entry>::split_mut(&mut vm.heap);
    let found = arena.mutate_bytes(payload, |table| {
        if !table.is_indexed() {
            return (Err(None), None);
        }
        let hash = hash_parts(key, strings, bigints);
        match table.probe(hash, |stored| {
            same_value_zero_parts(stored, key, strings, bigints)
        }) {
            Some(at) => {
                table.update(at, (key, value));
                (Ok(at), None)
            }
            None => (Err(Some(hash)), None),
        }
    });
    match found {
        Some(Ok(at)) => {
            if value.is_gc_managed() {
                arena.note_write_at(payload, at);
            }
        }
        Some(Err(hash)) => store_insert_slow(vm, payload, (key, value), hash),
        None => {}
    }
}

#[cfg(test)]
pub(crate) fn set_add_value(vm: &mut Vm, payload: u32, value: Value) {
    let value = canonical_key(value);
    let (arena, strings, bigints) = <Value as Entry>::split_mut(&mut vm.heap);
    let found = arena.mutate_bytes(payload, |table| {
        if !table.is_indexed() {
            return (Err(None), None);
        }
        let hash = hash_parts(value, strings, bigints);
        if table
            .probe(hash, |stored| {
                same_value_zero_parts(stored, value, strings, bigints)
            })
            .is_some()
        {
            return (Ok(()), None);
        }
        (Err(Some(hash)), None)
    });
    if let Some(Err(hash)) = found {
        store_insert_slow(vm, payload, value, hash);
    }
}

pub(crate) fn map_store_obj(vm: &mut Vm, id: ObjectId, payload: u32, key: Value, value: Value) {
    let key = canonical_key(key);
    let (arena, strings, bigints) = <(Value, Value) as Entry>::split_mut(&mut vm.heap);
    let found = arena.mutate_bytes(payload, |table| {
        if !table.is_indexed() {
            return (Err(None), None);
        }
        let hash = hash_parts(key, strings, bigints);
        match table.probe(hash, |stored| {
            same_value_zero_parts(stored, key, strings, bigints)
        }) {
            Some(at) => {
                table.update(at, (key, value));
                (Ok(at), None)
            }
            None => (Err(Some(hash)), None),
        }
    });
    match found {
        Some(Ok(at)) => {
            if value.is_gc_managed() {
                arena.note_write_at(payload, at);
            }
        }
        Some(Err(hash)) => store_insert_slow(vm, payload, (key, value), hash),
        None => init_and_store(vm, id, (key, value)),
    }
}

pub(crate) fn set_add_obj(vm: &mut Vm, id: ObjectId, payload: u32, value: Value) {
    let value = canonical_key(value);
    let (arena, strings, bigints) = <Value as Entry>::split_mut(&mut vm.heap);
    let found = arena.mutate_bytes(payload, |table| {
        if !table.is_indexed() {
            return (Err(None), None);
        }
        let hash = hash_parts(value, strings, bigints);
        if table
            .probe(hash, |stored| {
                same_value_zero_parts(stored, value, strings, bigints)
            })
            .is_some()
        {
            return (Ok(()), None);
        }
        (Err(Some(hash)), None)
    });
    match found {
        Some(Err(hash)) => store_insert_slow(vm, payload, value, hash),
        Some(Ok(())) => {}
        None => init_and_store(vm, id, value),
    }
}

pub(super) fn clear<E: Entry>(vm: &mut Vm, payload: u32) {
    if let Some(mut table) = E::arena_mut(&mut vm.heap).get_raw_mut(payload) {
        table.clear();
    }
}

pub(super) fn size<E: Entry>(vm: &Vm, payload: u32) -> usize {
    let table = E::arena(&vm.heap).get_raw(payload);
    table.map_or(0, |table| table.len())
}

/// The cursor stays valid while script runs between two calls, because it names the next entry
/// by its insertion number and not by a position that a compaction could move.
pub(crate) fn next_entry<E: Entry>(vm: &Vm, payload: u32, cursor: &mut u64) -> Option<E> {
    E::arena(&vm.heap).get_raw(payload)?.next_live(cursor)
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

/// Creates a `Map` entries iterator already positioned at `cursor`.
/// Used when a loop over a `Map` exits early after a `return` method was added.
pub(crate) fn map_iterator_at(vm: &mut Vm, target: Value, cursor: u64) -> Value {
    collection_iterator_at(
        vm,
        target,
        cursor,
        vm.intrinsics.map_iterator.proto,
        super::weak::MAP_ENTRIES,
    )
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

/// Advances a `Map.prototype.entries()` iterator into `(key, value)` without an array.
/// Returns `None` for any other receiver, or `Some(None)` once the iterator is exhausted.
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
