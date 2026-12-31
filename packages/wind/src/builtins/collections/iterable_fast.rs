// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Guarded direct iteration for plain arrays and strings whose built-in iterator is unchanged.

use alloc::format;
use alloc::vec::Vec;

use smallvec::SmallVec;

use super::weak::{Host, Sink, SYMBOL_ITERATOR, for_each_iterable, is_callable_value};
use crate::atom::Atom;
use crate::builtins::collections_ops::{hash_i32_keyed, hash_parts_with_seed, i32_hash_keys};
use crate::builtins::{R, err, make_array_owned};
use crate::error::ErrorKind;
use crate::heap::{DenseView, ElementsKind, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_element, get_property};

const ARRAY_ITER_GLOBALS: [&str; 3] = [
    "__ks_array_iter_fn",
    "__ks_array_iter_proto",
    "__ks_array_iter_next",
];
fn own_data_value(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let entry = crate::builtins::object::own_entry(vm, id, atom)?;
    if entry.flags.is_accessor() {
        return None;
    }
    Some(entry.value)
}

pub(super) fn capture_array_iterator_originals(vm: &mut Vm, host: Host<'_>) {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return;
    };
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let Some(iter_fn) = own_data_value(vm, array_proto, iter_atom) else {
        return;
    };
    if !is_callable_value(vm, iter_fn) {
        return;
    }
    let base = vm.enter_roots();
    vm.root_temp(iter_fn);
    let Ok(array) = make_array_owned(vm, Vec::new()) else {
        vm.exit_roots(base);
        return;
    };
    vm.root_temp(array);
    let proto_value = vm
        .call_value(iter_fn, array, &[], host)
        .ok()
        .and_then(Value::as_object)
        .and_then(|id| vm.heap.header(id).proto)
        .map(Value::from_object);
    let next_value = proto_value
        .and_then(Value::as_object)
        .and_then(|id| own_data_value(vm, id, Atom::NEXT));
    if let (Some(proto_value), Some(next_value)) = (proto_value, next_value) {
        vm.root_temp(proto_value);
        vm.root_temp(next_value);
        let values = [iter_fn, proto_value, next_value];
        for (name, value) in ARRAY_ITER_GLOBALS.into_iter().zip(values) {
            let atom = vm.atoms.intern(name);
            vm.declare_hidden(atom, value);
        }
    }
    vm.exit_roots(base);
}

/// Copies the elements that iterating `source` yields, when it is an array without holes and the
/// page has not changed how arrays iterate.
pub(crate) fn plain_array_values(vm: &mut Vm, source: Value) -> Option<SmallVec<[Value; 8]>> {
    let id = source.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let values: Option<SmallVec<[Value; 8]>> = (0..header.aux_u32)
            .map(|i| vm.heap.inline_value(id, i as u8))
            .map(|v| (!v.is_empty()).then_some(v))
            .collect();
        let values = values?;
        let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
        return (length.as_f64() == Some(values.len() as f64)).then_some(values);
    }
    let dense = vm.heap.elements.get(vm.heap.elements_of(id)?)?.as_dense()?;
    let values: SmallVec<[Value; 8]> = match dense {
        DenseView::I32(items) => items.iter().map(|&item| Value::from_i32(item)).collect(),
        DenseView::F64(items) => items.iter().map(|&item| Value::from_f64(item)).collect(),
        DenseView::Values(items) => SmallVec::from_slice(items),
        DenseView::Empty => return None,
    };
    let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
    (length.as_f64() == Some(values.len() as f64) && !values.iter().any(|value| value.is_empty()))
        .then_some(values)
}

pub(crate) fn array_fast_path_ok(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.proto != Some(array_proto) {
        return false;
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    if header.shape != ShapeId::DENSE_ARRAY
        && crate::builtins::object::own_entry(vm, id, iter_atom).is_some()
    {
        return false;
    }
    if crate::vm::arrays_are_intact(vm) {
        return true;
    }
    let (Some(orig_fn), Some(orig_proto), Some(orig_next)) = (
        vm.intrinsics.array_values,
        vm.intrinsics.array_iterator.proto,
        vm.intrinsics.array_iterator.next,
    ) else {
        return false;
    };
    let current_fn = own_data_value(vm, array_proto, iter_atom);
    let current_next = own_data_value(vm, orig_proto, Atom::NEXT);
    current_fn == Some(Value::from_object(orig_fn))
        && current_next == Some(Value::from_object(orig_next))
}

pub(super) fn proto_method(
    vm: &mut Vm,
    host: Host<'_>,
    instance: Value,
    proto: ObjectId,
    atom: Atom,
) -> R<Value> {
    let header = vm.heap.header(proto);
    if header.kind == ObjectKind::Ordinary
        && header.shape != ShapeId::PROXY
        && let Some(entry) = crate::builtins::object::own_entry(vm, proto, atom)
        && !entry.flags.is_accessor()
        && !entry.value.is_empty()
    {
        return Ok(entry.value);
    }
    get_property(vm, host, instance, atom)
}

fn is_native_fn(vm: &Vm, value: Value, expected: crate::vm::NativeFnPtr) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| core::ptr::fn_addr_eq(native.func, expected))
}

pub(super) fn fill_set(
    vm: &mut Vm,
    host: Host<'_>,
    set: Value,
    proto: ObjectId,
    iterable: Value,
    native_add: crate::vm::NativeFnPtr,
) -> R<()> {
    let adder = proto_method(vm, host, set, proto, Atom::ADD)?;
    if !is_callable_value(vm, adder) {
        return Err(err(ErrorKind::TypeError, "Set add method is not callable"));
    }
    vm.root_temp(adder);
    if !is_native_fn(vm, adder, native_add) {
        return for_each_iterable(vm, host, iterable, |vm, host, value| {
            vm.call_value(adder, set, &[value], host)?;
            Ok(())
        });
    }
    let Some(set_id) = set.as_object() else {
        return Ok(());
    };
    if let Some(source) = iterable.as_object() {
        if crate::vm::is_plain_set(vm, source) && clone_plain_table::<Value>(vm, set_id, source) {
            return Ok(());
        }
        if insert_dense_array_into_set(vm, set_id, source) {
            return Ok(());
        }
    }
    for_each_iterable(vm, host, iterable, |vm, _host, value| {
        let payload = vm.heap.header(set_id).payload as u32;
        super::keyed::set_add_obj(vm, set_id, payload, value);
        Ok(())
    })
}

fn insert_dense_i32_into_empty_set(
    table: &mut crate::heap::OrderedTable<Value>,
    items: &[i32],
    seed: u64,
) {
    let (k0, k1) = i32_hash_keys(seed);
    for &item in items {
        let key = Value::from_i32(item);
        let hash = hash_i32_keyed(k0, k1, item);
        let bits = key.to_bits();
        if let Err(empty_bucket) = table.probe_or_empty(hash, |stored| stored.to_bits() == bits)
            && table.try_push_indexed_at(key, hash, empty_bucket).is_none()
        {
            table.push_indexed_grow(key, hash, empty_bucket);
        }
    }
}

fn insert_dense_values_into_set(
    table: &mut crate::heap::OrderedTable<Value>,
    items: &[Value],
    seed: u64,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> bool {
    let mut wrote_gc = false;
    if table.is_indexed() {
        for &item in items {
            let entry = super::keyed::canonical_key(item);
            let write = super::keyed::store_indexed_with_seed(table, entry, seed, strings, bigints);
            wrote_gc |= write.is_some();
        }
        return wrote_gc;
    }
    for &item in items {
        let entry = super::keyed::canonical_key(item);
        let write = super::keyed::store_in_table(table, entry, strings, bigints);
        wrote_gc |= write.is_some();
    }
    wrote_gc
}

fn insert_inline_array_into_set(vm: &mut Vm, set_id: ObjectId, arr_id: ObjectId, len: u32) -> bool {
    if len == 0 {
        return true;
    }
    let mut buf = [Value::EMPTY; 4];
    let items = vm.heap.copy_inline_elements(arr_id, len, &mut buf);
    if items.iter().any(|v| v.is_empty()) {
        return false;
    }
    let payload = super::keyed::ensure_slot::<Value>(vm, set_id);
    let sets = &mut vm.heap.sets;
    let strings = &mut vm.heap.strings;
    let bigints = &vm.heap.bigints;
    let Some(mut table) = sets.get_raw_mut_removing(payload) else {
        return true;
    };
    table.reserve(items.len());
    let seed = strings.seed();
    if !table.is_indexed() && table.len() + items.len() > EAGER_INDEX {
        if table.is_empty() {
            table.init_empty_index(items.len());
        } else {
            table.build_index(|stored| hash_parts_with_seed(seed, stored, strings, bigints));
        }
    }
    let wrote_gc = insert_dense_values_into_set(&mut table, items, seed, strings, bigints);
    drop(table);
    if wrote_gc {
        sets.note_write(payload);
    }
    true
}

fn insert_dense_array_into_set(vm: &mut Vm, set_id: ObjectId, arr_id: ObjectId) -> bool {
    let header = vm.heap.header(arr_id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || !array_fast_path_ok(vm, arr_id)
    {
        return false;
    }
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        return insert_inline_array_into_set(vm, set_id, arr_id, header.aux_u32);
    }
    let Some(elements_id) = header.elements else {
        return true;
    };
    let elements = &vm.heap.elements;
    let Some(kind) = elements.get(elements_id) else {
        return true;
    };
    let Some(dense) = kind.as_dense() else {
        return false;
    };
    if let DenseView::Values(items) = dense
        && items.iter().any(|value| value.is_empty())
    {
        return false;
    }
    if dense.is_empty() {
        return true;
    }
    let payload = super::keyed::ensure_slot::<Value>(vm, set_id);
    let Some(kind) = vm.heap.elements.get(elements_id) else {
        return true;
    };
    let sets = &mut vm.heap.sets;
    let strings = &mut vm.heap.strings;
    let bigints = &vm.heap.bigints;
    let Some(mut table) = sets.get_raw_mut_removing(payload) else {
        return true;
    };
    let added = kind.len() as usize;
    table.reserve(added);
    let seed = strings.seed();
    if !table.is_indexed() && table.len() + added > EAGER_INDEX {
        if table.is_empty() {
            table.init_empty_index(added);
        } else {
            table.build_index(|stored| hash_parts_with_seed(seed, stored, strings, bigints));
        }
    }
    let mut wrote_gc = false;
    match kind.as_dense() {
        Some(DenseView::I32(items)) if table.is_empty() && table.is_indexed() => {
            insert_dense_i32_into_empty_set(&mut table, items, seed);
        }
        Some(DenseView::I32(items)) => {
            for &item in items {
                let write = super::keyed::store_in_table(
                    &mut table,
                    Value::from_i32(item),
                    strings,
                    bigints,
                );
                wrote_gc |= write.is_some();
            }
        }
        Some(DenseView::F64(items)) => {
            for &item in items {
                let entry = super::keyed::canonical_key(Value::from_f64(item));
                let write = super::keyed::store_in_table(&mut table, entry, strings, bigints);
                wrote_gc |= write.is_some();
            }
        }
        Some(DenseView::Values(items)) => {
            wrote_gc = insert_dense_values_into_set(&mut table, items, seed, strings, bigints);
        }
        Some(DenseView::Empty) | None => {}
    }
    drop(table);
    if wrote_gc {
        sets.note_write(payload);
    }
    true
}

/// Clones a plain `Map` or `Set` backing table directly into an unallocated `target_id`.
/// Reuses existing bucket hashes without re-hashing while keeping target write barriers intact.
fn clone_plain_table<E: crate::heap::Entry>(
    vm: &mut Vm,
    target_id: ObjectId,
    source: ObjectId,
) -> bool {
    if vm.heap.header(target_id).payload != 0 {
        return false;
    }
    let source_payload = vm.heap.header(source).payload as u32;
    if source_payload == 0 {
        return true;
    }
    let Some(cloned) = E::arena(&vm.heap)
        .get_raw(source_payload)
        .map(crate::heap::OrderedTable::clone_fresh)
    else {
        return true;
    };
    if cloned.is_empty() {
        return true;
    }
    let raw = E::arena_mut(&mut vm.heap).alloc_raw(cloned);
    let mut header = vm.heap.header(target_id);
    header.payload = u64::from(raw);
    vm.heap.set_header(target_id, &header);
    vm.heap.notice_buffers();
    true
}

pub(super) fn fill_map(
    vm: &mut Vm,
    host: Host<'_>,
    map: Value,
    proto: ObjectId,
    iterable: Value,
    native_set: crate::vm::NativeFnPtr,
) -> R<()> {
    let adder = proto_method(vm, host, map, proto, Atom::SET)?;
    if !is_callable_value(vm, adder) {
        return Err(err(ErrorKind::TypeError, "Map set method is not callable"));
    }
    vm.root_temp(adder);
    let direct = is_native_fn(vm, adder, native_set)
        .then(|| map.as_object())
        .flatten();
    if let Some(map_id) = direct
        && let Some(source) = iterable.as_object()
        && copy_plain_source_into_map(vm, map_id, source)
    {
        return Ok(());
    }
    for_each_iterable(vm, host, iterable, |vm, host, entry| {
        insert_map_entry(vm, host, map, adder, direct, entry)
    })
}

/// A table scans its entries until it holds this many, so a bulk insert indexes it first.
const EAGER_INDEX: usize = 8;

/// Copies a plain `Map`, or a dense array of entry pairs, into an empty `Map` without an
/// iterator. Returns `false` for anything else, leaving the map as it was.
fn copy_plain_source_into_map(vm: &mut Vm, map_id: ObjectId, source: ObjectId) -> bool {
    if crate::vm::is_plain_map(vm, source) {
        if clone_plain_table::<(Value, Value)>(vm, map_id, source) {
            return true;
        }
        let payload = vm.heap.header(source).payload as u32;
        let mut pairs: SmallVec<[(Value, Value); 16]> = SmallVec::new();
        if let Some(table) = vm.heap.maps.get_raw(payload) {
            pairs.reserve(table.len());
            for &(key, value) in table.entries() {
                if !key.is_empty() {
                    pairs.push((key, value));
                }
            }
        }
        insert_pairs(vm, map_id, &pairs);
        return true;
    }
    let Some(pairs) = dense_entry_pairs(vm, source) else {
        return false;
    };
    insert_pairs(vm, map_id, &pairs);
    true
}

/// The entry pairs of a plain array whose elements are all two-element dense arrays.
fn dense_entry_pairs(vm: &mut Vm, id: ObjectId) -> Option<SmallVec<[(Value, Value); 16]>> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || !array_fast_path_ok(vm, id)
    {
        return None;
    }
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let len = header.aux_u32;
        let mut pairs = SmallVec::with_capacity(len as usize);
        for index in 0..len {
            let item = vm.heap.inline_value(id, index as u8);
            pairs.push(dense_entry_pair(vm, item.as_object()?)?);
        }
        return Some(pairs);
    }
    let elements = header.elements?;
    let Some(ElementsKind::PackedValues(items)) = vm.heap.elements.get(elements) else {
        return None;
    };
    let mut pairs = SmallVec::with_capacity(items.len());
    for &item in items {
        pairs.push(dense_entry_pair(vm, item.as_object()?)?);
    }
    Some(pairs)
}

/// Inserts entry pairs into an empty map table, reserving room once.
fn insert_pairs(vm: &mut Vm, map_id: ObjectId, pairs: &[(Value, Value)]) {
    if pairs.is_empty() {
        return;
    }
    let payload = super::keyed::ensure_slot::<(Value, Value)>(vm, map_id);
    let maps = &mut vm.heap.maps;
    let strings = &mut vm.heap.strings;
    let bigints = &vm.heap.bigints;
    let Some(mut table) = maps.get_raw_mut_removing(payload) else {
        return;
    };
    table.reserve(pairs.len());
    let seed = strings.seed();
    if !table.is_indexed() && table.len() + pairs.len() > EAGER_INDEX {
        if table.is_empty() {
            table.init_empty_index(pairs.len());
        } else {
            table.build_index(|stored| hash_parts_with_seed(seed, stored, strings, bigints));
        }
    }
    let mut wrote_gc = false;
    if table.is_indexed() {
        for &(key, value) in pairs {
            let entry = (super::keyed::canonical_key(key), value);
            let write =
                super::keyed::store_indexed_with_seed(&mut table, entry, seed, strings, bigints);
            wrote_gc |= write.is_some();
        }
    } else {
        for &(key, value) in pairs {
            let entry = (super::keyed::canonical_key(key), value);
            let write = super::keyed::store_in_table(&mut table, entry, strings, bigints);
            wrote_gc |= write.is_some();
        }
    }
    drop(table);
    if wrote_gc {
        maps.note_write(payload);
    }
}

fn dense_entry_pair(vm: &Vm, id: ObjectId) -> Option<(Value, Value)> {
    if let Some(pair) = vm.heap.inline_array_pair(id) {
        return Some(pair);
    }
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let dense = vm.heap.elements.get(header.elements?)?.as_dense()?;
    match dense {
        DenseView::I32(items) => Some((
            Value::from_i32(*items.first()?),
            Value::from_i32(*items.get(1)?),
        )),
        DenseView::F64(items) => Some((
            Value::from_f64(*items.first()?),
            Value::from_f64(*items.get(1)?),
        )),
        DenseView::Values(items) => {
            let key = *items.first()?;
            let value = *items.get(1)?;
            (!key.is_empty() && !value.is_empty()).then_some((key, value))
        }
        DenseView::Empty => None,
    }
}

fn store_map_entry(
    vm: &mut Vm,
    host: Host<'_>,
    map: Value,
    adder: Value,
    direct: Option<ObjectId>,
    key: Value,
    value: Value,
) -> R<()> {
    if let Some(map_id) = direct {
        let payload = vm.heap.header(map_id).payload as u32;
        super::keyed::map_store_obj(vm, map_id, payload, key, value);
        return Ok(());
    }
    vm.call_value(adder, map, &[key, value], host)?;
    Ok(())
}

fn insert_map_entry(
    vm: &mut Vm,
    host: Host<'_>,
    map: Value,
    adder: Value,
    direct: Option<ObjectId>,
    entry: Value,
) -> R<()> {
    let Some(entry_id) = entry.as_object() else {
        let message = format!(
            "Iterator value {} is not an entry object",
            crate::builtins::describe::value_text(vm, entry)
        );
        return Err(err(ErrorKind::TypeError, &message));
    };
    if let Some((key, value)) = dense_entry_pair(vm, entry_id) {
        return store_map_entry(vm, host, map, adder, direct, key, value);
    }
    let inner = vm.enter_roots();
    let step = (|| -> R<()> {
        let key = get_element(vm, host, entry, Value::from_i32(0))?;
        vm.root_temp(key);
        let value = get_element(vm, host, entry, Value::from_i32(1))?;
        vm.root_temp(value);
        store_map_entry(vm, host, map, adder, direct, key, value)
    })();
    vm.exit_roots(inner);
    step
}

/// Whether strings still iterate the built-in way, from the cached iteration epoch.
pub(crate) fn string_fast_path_ok(vm: &mut Vm) -> bool {
    crate::vm::string_is_intact(vm)
}

fn apply_value(vm: &mut Vm, host: Host<'_>, value: Value, f: &mut Sink<'_, '_>) -> R<()> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let outcome = f(vm, host, value);
    vm.exit_roots(base);
    outcome
}

pub(super) fn for_each_string(
    vm: &mut Vm,
    host: Host<'_>,
    id: crate::value::StringId,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    // A rope or slice flattens once here, so each step reads a flat string instead of
    // walking its links; the callback runs JS, so no borrow is held between steps.
    vm.heap.strings.flatten(id);
    let mut index = 0u32;
    while let Some((piece, next)) = vm.heap.strings.next_code_point(id, index) {
        index = next;
        apply_value(vm, host, Value::from_string(piece), f)?;
    }
    Ok(())
}

pub(super) fn for_each_array(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    let mut index = 0u32;
    while index < crate::builtins::array_len(vm, id) {
        let mut value = crate::builtins::array_get(vm, id, index);
        if value.is_undefined() {
            // A hole may be inherited, and an element may have a getter.
            let key = Value::from_u32(index);
            value = crate::vm::get_element(vm, host, Value::from_object(id), key)?;
        }
        index += 1;
        apply_value(vm, host, value, f)?;
    }
    Ok(())
}
