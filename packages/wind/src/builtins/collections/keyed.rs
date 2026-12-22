// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyed access to the `Map` and `Set` tables of a heap, by the payload index of their object.
//! `(Value, Value)` entries select a `Map` and `Value` entries a `Set`.

use crate::builtins::collections_ops::{hash_value, same_value_zero};
use crate::heap::{Entry, Heap};
use crate::value::Value;
use crate::vm::Vm;

struct Place {
    at: Option<usize>,
    hash: Option<u32>,
}

/// A scanned table never needs a hash, so a lookup in a small collection does not read the
/// whole text of a long string key.
fn locate<E: Entry>(heap: &mut Heap, payload: u32, key: Value) -> Option<Place> {
    let table = E::arena(heap).get_raw(payload)?;
    if !table.is_indexed() {
        let at = table.scan(|stored| same_value_zero(stored, key, heap));
        return Some(Place { at, hash: None });
    }
    let hash = hash_value(key, heap);
    let table = E::arena(heap).get_raw(payload)?;
    let at = table.probe(hash, |stored| same_value_zero(stored, key, heap));
    Some(Place {
        at,
        hash: Some(hash),
    })
}

fn build_index<E: Entry>(heap: &mut Heap, payload: u32) {
    let mut table = {
        let Some(mut slot) = E::arena_mut(heap).get_raw_mut(payload) else {
            return;
        };
        core::mem::take(&mut *slot)
    };
    table.build_index(|key| hash_value(key, heap));
    if let Some(mut slot) = E::arena_mut(heap).get_raw_mut(payload) {
        *slot = table;
    }
}

pub(super) fn canonical_key(key: Value) -> Value {
    match key.as_f64() {
        Some(number) if number == 0.0 && number.is_sign_negative() => Value::from_i32(0),
        _ => key,
    }
}

pub(super) fn lookup<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> Option<E> {
    let at = locate::<E>(&mut vm.heap, payload, key)?.at?;
    E::arena(&vm.heap).get_raw(payload)?.get(at)
}

fn store<E: Entry>(vm: &mut Vm, payload: u32, entry: E) {
    let heap = &mut vm.heap;
    let Some(Place { at, mut hash }) = locate::<E>(heap, payload, entry.key()) else {
        return;
    };
    let full = E::arena(heap)
        .get_raw(payload)
        .is_some_and(|table| table.needs_index());
    if at.is_none() && full {
        build_index::<E>(heap, payload);
        hash = Some(hash_value(entry.key(), heap));
    }
    match at {
        Some(at) => {
            let Some(mut table) = E::arena_mut(heap).get_raw_mut_at(payload, at) else {
                return;
            };
            table.update(at, entry);
        }
        None => {
            let table = E::arena(heap).get_raw(payload);
            let end = table.map_or(0, |table| table.entries().len());
            let Some(mut table) = E::arena_mut(heap).get_raw_mut_at(payload, end) else {
                return;
            };
            table.push(entry, hash);
        }
    }
}

pub(super) fn map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    store(vm, payload, (canonical_key(key), value));
}

pub(super) fn set_add_value(vm: &mut Vm, payload: u32, value: Value) {
    store(vm, payload, canonical_key(value));
}

pub(super) fn remove<E: Entry>(vm: &mut Vm, payload: u32, key: Value) -> bool {
    let heap = &mut vm.heap;
    let Some(Place { at: Some(at), hash }) = locate::<E>(heap, payload, key) else {
        return false;
    };
    let arena = E::arena_mut(heap);
    let table = arena.get_raw_mut_removing(payload);
    if table.is_some_and(|mut table| table.remove(at, hash)) {
        arena.note_write(payload);
    }
    true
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
pub(super) fn next_entry<E: Entry>(vm: &Vm, payload: u32, cursor: &mut u64) -> Option<E> {
    E::arena(&vm.heap).get_raw(payload)?.next_live(cursor)
}
