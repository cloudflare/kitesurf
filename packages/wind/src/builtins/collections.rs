// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Map`, `Set`, collection iterators, and ES2025 Set algebra builtins.

mod finalization;
mod iterable_fast;
#[cfg(test)]
mod iterable_tests;
mod weak;

pub use finalization::run_finalization_cleanup_jobs;
pub(crate) use weak::for_each_iterable;

use crate::atom::Atom;
use crate::builtins::collections_ops::{SetOps, same_value_zero};
use crate::builtins::symbol::SYMBOL_SPECIES;
use crate::builtins::{
    FALSE, R, TRUE, arg, ctor, err, fresh_object, make_array_owned, method, to_bool, to_num,
    with_roots,
};
use crate::compiler::bytecode::ChunkFlags;
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, MapData, ObjHeader, ObjectKind, SetData, SlabClass};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_element, get_property, set_element};
use weak::{
    ACCESSOR_FLAGS, HIDDEN_INDEX, HIDDEN_ITER_PROTO, HIDDEN_TARGET, Host, MAP_ENTRIES, MAP_KEYS,
    MAP_VALUES, METHOD_FLAGS, SET_ENTRIES, SET_VALUES, canonical_key, create_dict_proto,
    current_iterator_symbol, define_method, get_dict_value, global_proto, is_callable_value,
    iter_result, map_find_index, map_live_count, map_remove, map_store, require_new, set_add_value,
    set_dict_entry, set_find_index, set_live_count, set_live_values, set_remove_value,
    this_payload, update_dict_value,
};

fn bool_value(flag: bool) -> Value {
    if flag { TRUE } else { FALSE }
}

fn alloc_map_instance(vm: &mut Vm, proto: ObjectId, entries: Vec<(Value, Value)>) -> Value {
    let raw = vm.heap.maps.alloc_raw(MapData { entries });
    let mut header = ObjHeader::new(ObjectKind::Map);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

fn alloc_set_instance(vm: &mut Vm, proto: ObjectId, entries: Vec<Value>) -> Value {
    let raw = vm.heap.sets.alloc_raw(SetData { entries });
    let mut header = ObjHeader::new(ObjectKind::Set);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

fn map_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "Map")?;
    let proto = global_proto(vm, host, "Map")?;
    let base = vm.enter_roots();
    let map = alloc_map_instance(vm, proto, Vec::new());
    vm.root_temp(map);
    let outcome = (|| -> R<()> {
        let iterable = arg(args, 0);
        if iterable.is_undefined() || iterable.is_null() {
            return Ok(());
        }
        let adder_atom = vm.atoms.intern("set");
        let adder = get_property(vm, host, map, adder_atom)?;
        if !is_callable_value(vm, adder) {
            return Err(err(ErrorKind::TypeError, "Map set method is not callable"));
        }
        for_each_iterable(vm, host, iterable, |vm, host, entry| {
            if entry.as_object().is_none() {
                return Err(err(
                    ErrorKind::TypeError,
                    "Iterator value is not an entry object",
                ));
            }
            let inner = vm.enter_roots();
            let step = (|| -> R<()> {
                let key = get_element(vm, host, entry, Value::from_i32(0))?;
                vm.root_temp(key);
                let value = get_element(vm, host, entry, Value::from_i32(1))?;
                vm.root_temp(value);
                vm.call_value(adder, map, &[key, value], host)?;
                Ok(())
            })();
            vm.exit_roots(inner);
            step
        })
    })();
    let result = match outcome {
        Ok(()) => Ok(map),
        Err(error) => Err(error),
    };
    vm.exit_roots(base);
    result
}

fn set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "Set")?;
    let proto = global_proto(vm, host, "Set")?;
    let base = vm.enter_roots();
    let set = alloc_set_instance(vm, proto, Vec::new());
    vm.root_temp(set);
    let outcome = (|| -> R<()> {
        let iterable = arg(args, 0);
        if iterable.is_undefined() || iterable.is_null() {
            return Ok(());
        }
        let adder_atom = vm.atoms.intern("add");
        let adder = get_property(vm, host, set, adder_atom)?;
        if !is_callable_value(vm, adder) {
            return Err(err(ErrorKind::TypeError, "Set add method is not callable"));
        }
        for_each_iterable(vm, host, iterable, |vm, host, value| {
            vm.call_value(adder, set, &[value], host)?;
            Ok(())
        })
    })();
    let result = match outcome {
        Ok(()) => Ok(set),
        Err(error) => Err(error),
    };
    vm.exit_roots(base);
    result
}

#[rustfmt::skip]
fn map_size_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "size called on incompatible receiver")?;
    Ok(Value::from_i32(map_live_count(vm, p) as i32))
}

#[rustfmt::skip]
fn set_size_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "size called on incompatible receiver")?;
    Ok(Value::from_i32(set_live_count(vm, p) as i32))
}

#[rustfmt::skip]
fn map_value_at(vm: &Vm, p: u32, pos: usize) -> Value {
    vm.heap.maps.get_raw(p).and_then(|d| d.entries.get(pos)).map_or(Value::UNDEFINED, |&(_, value)| value)
}

#[rustfmt::skip]
fn map_get(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    Ok(map_find_index(vm, p, arg(args, 0)).map_or(Value::UNDEFINED, |pos| map_value_at(vm, p, pos)))
}

fn map_set(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    map_store(vm, p, arg(args, 0), arg(args, 1));
    Ok(this)
}

fn map_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    Ok(bool_value(map_find_index(vm, p, arg(args, 0)).is_some()))
}

fn map_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    Ok(bool_value(map_remove(vm, p, arg(args, 0))))
}

fn map_clear(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    if let Some(data) = vm.heap.maps.get_raw_mut(p) {
        data.entries.fill((Value::EMPTY, Value::EMPTY));
    }
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
fn map_get_or_insert(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    let key = canonical_key(arg(args, 0)); let value = arg(args, 1);
    if let Some(pos) = map_find_index(vm, p, key) { return Ok(map_value_at(vm, p, pos)); }
    map_store(vm, p, key, value); Ok(value)
}

#[rustfmt::skip]
fn map_get_or_insert_computed(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    let callback = arg(args, 1);
    if !is_callable_value(vm, callback) { return Err(err(ErrorKind::TypeError, "getOrInsertComputed callback is not callable")); }
    let key = canonical_key(arg(args, 0));
    if let Some(pos) = map_find_index(vm, p, key) { return Ok(map_value_at(vm, p, pos)); }
    with_roots(vm, |vm| { vm.root_temp(key); let value = vm.call_value(callback, Value::UNDEFINED, &[key], host)?; vm.root_temp(value); map_store(vm, p, key, value); Ok(value) })
}

#[rustfmt::skip]
fn weak_key_ok(vm: &Vm, value: Value) -> bool {
    if value.as_object().is_some() { return true; }
    let Some(id) = value.as_symbol() else { return false; };
    match vm.heap.symbol(id) { Some(data) => !data.registered, None => id.is_well_known() }
}

#[rustfmt::skip]
fn weak_key_live(vm: &Vm, value: Value) -> bool {
    if let Some(id) = value.as_object() { return vm.heap.is_live(id); }
    match value.as_symbol() { Some(id) if id.is_gc_managed() => vm.heap.symbol(id).is_some(), Some(_) => true, None => false }
}

#[rustfmt::skip]
fn weak_map_prune(vm: &mut Vm, p: u32) {
    let dead: Vec<usize> = vm.heap.weak_maps.get_raw(p).map_or_else(Vec::new, |d| d.entries.iter().enumerate().filter(|(_, (k, _))| !weak_key_live(vm, *k)).map(|(i, _)| i).collect());
    if let Some(data) = vm.heap.weak_maps.get_raw_mut(p) { for &i in dead.iter().rev() { data.entries.remove(i); } }
}

#[rustfmt::skip]
fn weak_map_get_value(vm: &Vm, p: u32, key: Value) -> Option<Value> {
    let data = vm.heap.weak_maps.get_raw(p)?;
    data.entries.iter().find(|&&(k, _)| same_value_zero(k, key, &vm.heap)).map(|&(_, v)| v)
}

#[rustfmt::skip]
fn weak_map_set_value(vm: &mut Vm, p: u32, key: Value, value: Value) {
    let pos = vm.heap.weak_maps.get_raw(p).and_then(|d| d.entries.iter().position(|&(k, _)| same_value_zero(k, key, &vm.heap)));
    if let Some(data) = vm.heap.weak_maps.get_raw_mut(p) {
        if let Some(pos) = pos { data.entries[pos].1 = value; } else { data.entries.push((key, value)); }
    }
}

#[rustfmt::skip]
fn weak_map_get_or_insert(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap method on non-WeakMap")?;
    let key = arg(args, 0); let value = arg(args, 1);
    if !weak_key_ok(vm, key) { return Err(err(ErrorKind::TypeError, "Invalid value used as weak collection key")); }
    weak_map_prune(vm, p);
    if let Some(found) = weak_map_get_value(vm, p, key) { return Ok(found); }
    weak_map_set_value(vm, p, key, value); Ok(value)
}

#[rustfmt::skip]
fn weak_map_get_or_insert_computed(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap method on non-WeakMap")?;
    let key = arg(args, 0); let callback = arg(args, 1);
    if !weak_key_ok(vm, key) { return Err(err(ErrorKind::TypeError, "Invalid value used as weak collection key")); }
    if !is_callable_value(vm, callback) { return Err(err(ErrorKind::TypeError, "getOrInsertComputed callback is not callable")); }
    weak_map_prune(vm, p);
    if let Some(found) = weak_map_get_value(vm, p, key) { return Ok(found); }
    with_roots(vm, |vm| { vm.root_temp(key); let value = vm.call_value(callback, Value::UNDEFINED, &[key], host)?; vm.root_temp(value); weak_map_set_value(vm, p, key, value); Ok(value) })
}

fn set_add(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    set_add_value(vm, p, arg(args, 0));
    Ok(this)
}

fn set_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    Ok(bool_value(set_find_index(vm, p, arg(args, 0)).is_some()))
}

fn set_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    Ok(bool_value(set_remove_value(vm, p, arg(args, 0))))
}

fn set_clear(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let p = this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    if let Some(data) = vm.heap.sets.get_raw_mut(p) {
        data.entries.fill(Value::EMPTY);
    }
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
fn callback_this(vm: &Vm, callback: Value, this_arg: Value) -> Value {
    if !this_arg.is_undefined() && !this_arg.is_null() { return this_arg; }
    let Some(id) = callback.as_object() else { return this_arg; };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure { return this_arg; }
    let Some(chunk) = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk) else { return this_arg; };
    let Some(body) = vm.chunks.get(chunk).and_then(|c| c.as_resident()) else { return this_arg; };
    if body.flags.has(ChunkFlags::ARROW) || body.flags.has(ChunkFlags::STRICT) { return this_arg; }
    vm.global_object.map_or(this_arg, Value::from_object)
}

#[rustfmt::skip]
fn collection_for_each(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], is_map: bool, message: &'static str) -> R<Value> {
    let kind = if is_map { ObjectKind::Map } else { ObjectKind::Set };
    let payload = this_payload(vm, this, kind, message)?;
    let callback = arg(args, 0);
    if !is_callable_value(vm, callback) { return Err(err(ErrorKind::TypeError, "forEach callback is not callable")); }
    let this_arg = callback_this(vm, callback, arg(args, 1));
    let mut index = 0usize;
    loop {
        if is_map {
            let Some((key, value)) = vm.heap.maps.get_raw(payload).and_then(|d| d.entries.get(index)).copied() else { return Ok(Value::UNDEFINED); };
            index += 1;
            if !key.is_empty() { vm.call_value(callback, this_arg, &[value, key, this], host)?; }
        } else {
            let Some(value) = vm.heap.sets.get_raw(payload).and_then(|d| d.entries.get(index)).copied() else { return Ok(Value::UNDEFINED); };
            index += 1;
            if !value.is_empty() { vm.call_value(callback, this_arg, &[value, value, this], host)?; }
        }
    }
}

fn map_for_each(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    collection_for_each(vm, host, this, args, true, "Map method on non-Map")
}

fn set_for_each(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    collection_for_each(vm, host, this, args, false, "Set method on non-Set")
}

#[rustfmt::skip]
fn create_iterator(vm: &mut Vm, host: Host<'_>, target: Value, ctor_name: &str, kind: u32) -> R<Value> {
    let proto = global_proto(vm, host, ctor_name)?;
    let hidden_atom = vm.atoms.intern(HIDDEN_ITER_PROTO);
    let iter_proto = get_property(vm, host, Value::from_object(proto), hidden_atom)?;
    let Some(iter_proto) = iter_proto.as_object() else { return Err(err(ErrorKind::TypeError, "iterator prototype missing")); };
    let mut dict = DictObject::new();
    let target_atom = vm.atoms.intern(HIDDEN_TARGET);
    let index_atom = vm.atoms.intern(HIDDEN_INDEX);
    dict.insert(target_atom, PropertyFlags::NONE, target, Value::UNDEFINED);
    dict.insert(index_atom, PropertyFlags::NONE, Value::from_i32(0), Value::UNDEFINED);
    let raw = vm.heap.dicts.alloc_raw(dict);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.aux = raw;
    header.proto = Some(iter_proto);
    header.aux_u32 = kind;
    Ok(Value::from_object(vm.rooted_alloc_object(SlabClass::Class3, header)))
}

fn map_keys(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    create_iterator(vm, host, this, "Map", MAP_KEYS)
}

fn map_values(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    create_iterator(vm, host, this, "Map", MAP_VALUES)
}

fn map_entries(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    this_payload(vm, this, ObjectKind::Map, "Map method on non-Map")?;
    create_iterator(vm, host, this, "Map", MAP_ENTRIES)
}

fn set_values(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    create_iterator(vm, host, this, "Set", SET_VALUES)
}

fn set_entries(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")?;
    create_iterator(vm, host, this, "Set", SET_ENTRIES)
}

fn collection_iter_next(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    range: core::ops::RangeInclusive<u32>,
    message: &'static str,
    is_map: bool,
) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, message));
    };
    let header = vm.heap.header(id);
    if vm.heap.kind_of(id) != ObjectKind::Ordinary || !range.contains(&header.aux_u32) {
        return Err(err(ErrorKind::TypeError, message));
    }
    let kind = header.aux_u32;
    let target_atom = vm.atoms.intern(HIDDEN_TARGET);
    let index_atom = vm.atoms.intern(HIDDEN_INDEX);
    let target =
        get_dict_value(vm, id, target_atom).ok_or_else(|| err(ErrorKind::TypeError, message))?;
    let index = get_dict_value(vm, id, index_atom)
        .and_then(|value| value.as_i32())
        .unwrap_or(0)
        .max(0) as usize;
    let target_kind = if is_map {
        ObjectKind::Map
    } else {
        ObjectKind::Set
    };
    let target_id = target
        .as_object()
        .filter(|&tid| vm.heap.kind_of(tid) == target_kind)
        .ok_or_else(|| err(ErrorKind::TypeError, message))?;
    let payload = vm.heap.header(target_id).payload as u32;
    let (new_index, item) = if is_map {
        next_map_iteration(vm, payload, index, kind)?
    } else {
        next_set_iteration(vm, payload, index, kind)?
    };
    let stored_index = if item.is_some() {
        new_index as i32
    } else {
        i32::MAX
    };
    update_dict_value(vm, id, index_atom, Value::from_i32(stored_index));
    match item {
        Some(value) => iter_result(vm, host, value, false),
        None => iter_result(vm, host, Value::UNDEFINED, true),
    }
}

#[rustfmt::skip]
fn next_map_iteration(vm: &mut Vm, payload: u32, mut index: usize, kind: u32) -> R<(usize, Option<Value>)> {
    loop {
        let entry = vm.heap.maps.get_raw(payload).and_then(|d| d.entries.get(index)).copied();
        let Some((key, value)) = entry else {
            let len = vm.heap.maps.get_raw(payload).map_or(index, |d| d.entries.len());
            return Ok((len, None));
        };
        index += 1;
        if key.is_empty() { continue; }
        let item = match kind { MAP_KEYS => key, MAP_VALUES => value, _ => make_array_owned(vm, vec![key, value])? };
        return Ok((index, Some(item)));
    }
}

#[rustfmt::skip]
fn next_set_iteration(vm: &mut Vm, payload: u32, mut index: usize, kind: u32) -> R<(usize, Option<Value>)> {
    loop {
        let value = vm.heap.sets.get_raw(payload).and_then(|d| d.entries.get(index)).copied();
        let Some(value) = value else {
            let len = vm.heap.sets.get_raw(payload).map_or(index, |d| d.entries.len());
            return Ok((len, None));
        };
        index += 1;
        if value.is_empty() { continue; }
        let item = if kind == SET_VALUES { value } else { make_array_owned(vm, vec![value, value])? };
        return Ok((index, Some(item)));
    }
}

fn map_iter_next(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    collection_iter_next(
        vm,
        host,
        this,
        MAP_KEYS..=MAP_ENTRIES,
        "not a Map Iterator",
        true,
    )
}

fn set_iter_next(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    collection_iter_next(
        vm,
        host,
        this,
        SET_VALUES..=SET_ENTRIES,
        "not a Set Iterator",
        false,
    )
}

fn map_group_by(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let items = arg(args, 0);
    let callback = arg(args, 1);
    if !is_callable_value(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "Map.groupBy callback is not callable",
        ));
    }
    let proto = global_proto(vm, host, "Map")?;
    let base = vm.enter_roots();
    let map_value = alloc_map_instance(vm, proto, Vec::new());
    vm.root_temp(map_value);
    let Some(map_id) = map_value.as_object() else {
        vm.exit_roots(base);
        return Err(err(ErrorKind::InternalError, "Map allocation failed"));
    };
    let payload = vm.heap.header(map_id).payload as u32;
    let mut index = 0i32;
    let outcome = for_each_iterable(vm, host, items, |vm, host, item| {
        let mapped = vm.call_value(
            callback,
            Value::UNDEFINED,
            &[item, Value::from_i32(index)],
            host,
        )?;
        index += 1;
        let key = canonical_key(mapped);
        let inner = vm.enter_roots();
        vm.root_temp(item);
        vm.root_temp(mapped);
        vm.root_temp(key);
        let result = group_into_map(vm, host, payload, key, item);
        vm.exit_roots(inner);
        result
    });
    let result = match outcome {
        Ok(()) => Ok(map_value),
        Err(error) => Err(error),
    };
    vm.exit_roots(base);
    result
}

fn group_into_map(vm: &mut Vm, host: Host<'_>, payload: u32, key: Value, item: Value) -> R<()> {
    if let Some(pos) = map_find_index(vm, payload, key) {
        let group = vm
            .heap
            .maps
            .get_raw(payload)
            .and_then(|d| d.entries.get(pos))
            .map_or(Value::UNDEFINED, |&(_, v)| v);
        if let Some(group_id) = group
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
        {
            let length = crate::builtins::array_len(vm, group_id);
            let _ = set_element(vm, host, group, Value::from_i32(length as i32), item, false)?;
            return Ok(());
        }
    }
    let group = make_array_owned(vm, vec![item])?;
    map_store(vm, payload, key, group);
    Ok(())
}

struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

#[rustfmt::skip]
fn set_record(vm: &mut Vm, host: Host<'_>, value: Value) -> R<SetRecord> {
    if value.as_object().is_none() { return Err(err(ErrorKind::TypeError, "Set operation argument is not an object")); }
    let size_atom = vm.atoms.intern("size");
    let raw_size = get_property(vm, host, value, size_atom)?;
    let num_size = to_num(vm, raw_size)?;
    if num_size.is_nan() { return Err(err(ErrorKind::TypeError, "Set-like object size is NaN")); }
    let int_size = num_size.trunc();
    if int_size < 0.0 { return Err(err(ErrorKind::RangeError, "Set-like object size is negative")); }
    let has_atom = vm.atoms.intern("has");
    let has = get_property(vm, host, value, has_atom)?;
    if !is_callable_value(vm, has) { return Err(err(ErrorKind::TypeError, "Set-like has is not callable")); }
    let keys_atom = vm.atoms.intern("keys");
    let keys = get_property(vm, host, value, keys_atom)?;
    if !is_callable_value(vm, keys) { return Err(err(ErrorKind::TypeError, "Set-like keys is not callable")); }
    Ok(SetRecord { object: value, size: int_size, has, keys })
}

#[rustfmt::skip]
fn record_has(vm: &mut Vm, host: Host<'_>, record: &SetRecord, value: Value) -> R<bool> {
    let result = vm.call_value(record.has, record.object, &[value], host)?;
    Ok(to_bool(vm, result))
}

#[rustfmt::skip]
fn finish_set_ops(vm: &mut Vm, host: Host<'_>, ops: &SetOps) -> R<Value> {
    let proto = global_proto(vm, host, "Set")?;
    let entries: Vec<Value> = ops.iter().collect();
    let base = vm.enter_roots();
    for &value in &entries { vm.root_temp(value); }
    let result = alloc_set_instance(vm, proto, entries);
    vm.root_temp(result);
    vm.exit_roots(base);
    Ok(result)
}

#[rustfmt::skip]
fn set_this_payload(vm: &Vm, this: Value) -> R<u32> {
    this_payload(vm, this, ObjectKind::Set, "Set method on non-Set")
}

#[rustfmt::skip]
fn root_values(vm: &mut Vm, payload: u32) -> Vec<Value> {
    let values = set_live_values(vm, payload);
    for &value in &values { vm.root_temp(value); }
    values
}

#[rustfmt::skip]
fn for_each_live_set(vm: &mut Vm, payload: u32, mut f: impl FnMut(&mut Vm, Value) -> R<bool>) -> R<bool> {
    let mut index = 0usize;
    loop {
        let Some(value) = vm.heap.sets.get_raw(payload).and_then(|d| d.entries.get(index)).copied() else { return Ok(true); };
        index += 1;
        if value.is_empty() { continue; }
        if !f(vm, value)? { return Ok(false); }
    }
}

#[rustfmt::skip]
fn scan_record_keys(vm: &mut Vm, host: Host<'_>, record: &SetRecord, mut f: impl FnMut(&mut Vm, Host<'_>, Value) -> R<bool>) -> R<()> {
    let iterator = vm.call_value(record.keys, record.object, &[], host)?;
    if iterator.as_object().is_none() { return Err(err(ErrorKind::TypeError, "Set-like keys did not return an object")); }
    with_roots(vm, |vm| {
        vm.root_temp(iterator);
        let next = weak::iterator_next(vm, host, iterator)?;
        loop {
            let Some(value) = weak::iterator_step_value(vm, host, iterator, next)? else { return Ok(()); };
            let base = vm.enter_roots();
            vm.root_temp(value);
            let stop = f(vm, host, value);
            vm.exit_roots(base);
            if !stop? { weak::close_iterator(vm, host, iterator)?; return Ok(()); }
        }
    })
}

#[rustfmt::skip]
fn set_union(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut ops = SetOps::new();
        for &value in &root_values(vm, payload) { ops.add(value, &vm.heap); }
        scan_record_keys(vm, host, &record, |vm, _, value| {
            let key = canonical_key(value);
            vm.root_temp(key);
            ops.add(key, &vm.heap);
            Ok(true)
        })?;
        finish_set_ops(vm, host, &ops)
    })
}

#[rustfmt::skip]
fn set_intersection(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut ops = SetOps::new();
        if (set_live_count(vm, payload) as f64) <= record.size {
            for &value in &root_values(vm, payload) {
                if record_has(vm, host, &record, value)? { ops.add(value, &vm.heap); }
            }
        } else {
            scan_record_keys(vm, host, &record, |vm, _, value| {
                let key = canonical_key(value);
                vm.root_temp(key);
                if set_find_index(vm, payload, key).is_some() { ops.add(key, &vm.heap); }
                Ok(true)
            })?;
        }
        finish_set_ops(vm, host, &ops)
    })
}

#[rustfmt::skip]
fn set_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut ops = SetOps::new();
        if (set_live_count(vm, payload) as f64) <= record.size {
            for &value in &root_values(vm, payload) {
                if !record_has(vm, host, &record, value)? { ops.add(value, &vm.heap); }
            }
        } else {
            for &value in &root_values(vm, payload) { ops.add(value, &vm.heap); }
            scan_record_keys(vm, host, &record, |vm, _, value| {
                let key = canonical_key(value);
                ops.delete(key, &vm.heap);
                Ok(true)
            })?;
        }
        finish_set_ops(vm, host, &ops)
    })
}

#[rustfmt::skip]
fn set_symmetric_difference(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut ops = SetOps::new();
        for &value in &root_values(vm, payload) { ops.add(value, &vm.heap); }
        scan_record_keys(vm, host, &record, |vm, _, value| {
            let key = canonical_key(value);
            vm.root_temp(key);
            if set_find_index(vm, payload, key).is_some() { ops.delete(key, &vm.heap); } else { ops.add(key, &vm.heap); }
            Ok(true)
        })?;
        finish_set_ops(vm, host, &ops)
    })
}

#[rustfmt::skip]
fn set_is_subset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (set_live_count(vm, payload) as f64) > record.size { return Ok(FALSE); }
        let subset = for_each_live_set(vm, payload, |vm, value| record_has(vm, host, &record, value))?;
        Ok(bool_value(subset))
    })
}

#[rustfmt::skip]
fn set_is_superset_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (set_live_count(vm, payload) as f64) < record.size { return Ok(FALSE); }
        let mut result = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            if set_find_index(vm, payload, canonical_key(value)).is_none() { result = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(result)
    })
}

#[rustfmt::skip]
fn set_is_disjoint_from(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = set_this_payload(vm, this)?;
    let record = set_record(vm, host, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if (set_live_count(vm, payload) as f64) <= record.size {
            let disjoint = for_each_live_set(vm, payload, |vm, value| Ok(!record_has(vm, host, &record, value)?))?;
            return Ok(bool_value(disjoint));
        }
        let mut disjoint = TRUE;
        scan_record_keys(vm, host, &record, |vm, _, value| {
            if set_find_index(vm, payload, canonical_key(value)).is_some() { disjoint = FALSE; return Ok(false); }
            Ok(true)
        })?;
        Ok(disjoint)
    })
}

fn install_proto(
    vm: &mut Vm,
    proto: ObjectId,
    ctor_value: Value,
    methods: &[(&str, NativeFnPtr)],
    alias: Option<(&[&str], NativeFnPtr, Atom)>,
    accessor: (&str, NativeFnPtr),
    hidden_proto: ObjectId,
) {
    for &(name, func) in methods {
        let atom = vm.atoms.intern(name);
        define_method(vm, proto, atom, func);
    }
    if let Some((names, func, symbol_atom)) = alias {
        let first = names.first().copied().unwrap_or("method");
        let name_atom = vm.atoms.intern(first);
        let native = vm.register_native(name_atom, func);
        for &name in names {
            let atom = vm.atoms.intern(name);
            set_dict_entry(vm, proto, atom, METHOD_FLAGS, native);
        }
        set_dict_entry(vm, proto, symbol_atom, METHOD_FLAGS, native);
    }
    let atom = vm.atoms.intern(accessor.0);
    let get_name = format!("get {}", accessor.0);
    let get_atom = vm.atoms.intern(&get_name);
    let getter = vm.register_native(get_atom, accessor.1);
    crate::builtins::object::set_function_meta(vm, getter, &get_name, 0);
    if let Some(id) = getter.as_object() {
        let mut header = vm.heap.header(id);
        header.flags &= !FLAG_CTOR;
        vm.heap.set_header(id, &header);
    }
    set_dict_entry(vm, proto, atom, ACCESSOR_FLAGS, getter);
    let hidden = vm.atoms.intern(HIDDEN_ITER_PROTO);
    set_dict_entry(
        vm,
        proto,
        hidden,
        crate::shape::PropertyFlags::NONE,
        Value::from_object(hidden_proto),
    );
    let ctor_atom = vm.atoms.intern("constructor");
    set_dict_entry(vm, proto, ctor_atom, METHOD_FLAGS, ctor_value);
}

#[rustfmt::skip]
fn species_get(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { Ok(this) }

#[rustfmt::skip]
fn install_species(vm: &mut Vm, host: Host<'_>, ctor: Value, proto: ObjectId) {
    let Some(id) = ctor.as_object() else { return; };
    let name_atom = vm.atoms.intern("get [Symbol.species]");
    let getter = vm.register_native(name_atom, species_get);
    crate::builtins::object::set_function_meta(vm, getter, "get [Symbol.species]", 0);
    if let Some(gid) = getter.as_object() { let mut header = vm.heap.header(gid); header.flags &= !FLAG_CTOR; vm.heap.set_header(gid, &header); }
    let desc_id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class0, ShapeId::EMPTY, vm.intrinsics.object_proto);
    let get_atom = vm.atoms.intern("get");
    let _ = crate::builtins::object::define_data(vm, desc_id, get_atom, getter, PropertyFlags::DEFAULT);
    let conf_atom = vm.atoms.intern("configurable");
    let _ = crate::builtins::object::define_data(vm, desc_id, conf_atom, TRUE, PropertyFlags::DEFAULT);
    if let Some(obj) = crate::builtins::object::get_global(vm, "Object") {
        let dp_atom = vm.atoms.intern("defineProperty");
        if let Ok(dp) = get_property(vm, host, obj, dp_atom) {
            let _ = vm.call_value(dp, obj, &[ctor, Value::from_symbol(SYMBOL_SPECIES), Value::from_object(desc_id)], host);
        }
    }
    let proto_atom = vm.atoms.intern("prototype");
    let _ = crate::builtins::object::define_data(vm, id, proto_atom, Value::from_object(proto), PropertyFlags::NONE);
}

fn install_iter_proto(vm: &mut Vm, proto: ObjectId, next: NativeFnPtr, tag: &str) {
    let next_atom = vm.atoms.intern("next");
    define_method(vm, proto, next_atom, next);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_value = crate::builtins::sval(vm, tag);
    let _ = crate::builtins::object::define_data(
        vm,
        proto,
        tag_atom,
        tag_value,
        PropertyFlags::CONFIGURABLE,
    );
}

#[rustfmt::skip]
fn add_named_method(vm: &mut Vm, proto: ObjectId, name: &str, func: NativeFnPtr, length: u32) {
    let atom = vm.atoms.intern(name);
    let native = weak::define_method(vm, proto, atom, func);
    if let Some(id) = native.as_object() { let mut header = vm.heap.header(id); header.flags &= !crate::heap::FLAG_CTOR; vm.heap.set_header(id, &header); }
    crate::builtins::object::set_function_meta(vm, native, name, length);
}

#[rustfmt::skip]
fn install_all(vm: &mut Vm) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let sym = current_iterator_symbol(vm, &mut host);
    let object_proto = vm.intrinsics.object_proto;
    let root = |vm: &mut Vm, id: ObjectId| {
        vm.root_temp(Value::from_object(id));
    };
    let map_proto = create_dict_proto(vm, object_proto);
    root(vm, map_proto);
    let set_proto = create_dict_proto(vm, object_proto);
    root(vm, set_proto);
    let prototype_atom = vm.atoms.intern("prototype");
    let iterator_proto = crate::builtins::object::get_global(vm, "Iterator")
        .and_then(|value| get_property(vm, &mut host, value, prototype_atom).ok())
        .and_then(Value::as_object);
    let map_iter_proto = create_dict_proto(vm, iterator_proto.or(object_proto));
    root(vm, map_iter_proto);
    let set_iter_proto = create_dict_proto(vm, iterator_proto.or(object_proto));
    root(vm, set_iter_proto);
    let map_ctor_value = ctor(vm, &mut host, "Map", map_ctor, Some(map_proto));
    vm.root_temp(map_ctor_value);
    let set_ctor_value = ctor(vm, &mut host, "Set", set_ctor, Some(set_proto));
    vm.root_temp(set_ctor_value);
    let symbol = Atom::from_symbol(sym);
    install_proto(
        vm,
        map_proto,
        map_ctor_value,
        &[
            ("get", map_get),
            ("set", map_set),
            ("has", map_has),
            ("delete", map_delete),
            ("clear", map_clear),
            ("forEach", map_for_each),
            ("keys", map_keys),
            ("values", map_values),
        ],
        Some((&["entries"], map_entries, symbol)),
        ("size", map_size_getter),
        map_iter_proto,
    );
    install_species(vm, &mut host, map_ctor_value, map_proto);
    install_proto(
        vm,
        set_proto,
        set_ctor_value,
        &[
            ("add", set_add),
            ("has", set_has),
            ("delete", set_delete),
            ("clear", set_clear),
            ("forEach", set_for_each),
            ("entries", set_entries),
            ("union", set_union),
            ("intersection", set_intersection),
            ("difference", set_difference),
            ("symmetricDifference", set_symmetric_difference),
            ("isSubsetOf", set_is_subset_of),
            ("isSupersetOf", set_is_superset_of),
            ("isDisjointFrom", set_is_disjoint_from),
        ],
        Some((&["values", "keys"], set_values, symbol)),
        ("size", set_size_getter),
        set_iter_proto,
    );
    install_species(vm, &mut host, set_ctor_value, set_proto);
    install_iter_proto(vm, map_iter_proto, map_iter_next, "Map Iterator");
    install_iter_proto(vm, set_iter_proto, set_iter_next, "Set Iterator");
    add_named_method(vm, map_proto, "getOrInsert", map_get_or_insert, 2);
    add_named_method(vm, map_proto, "getOrInsertComputed", map_get_or_insert_computed, 2);
    method(vm, &mut host, map_ctor_value, "groupBy", map_group_by);
    weak::install(vm, &mut host);
    if let Ok(proto) = global_proto(vm, &mut host, "WeakMap") {
        add_named_method(vm, proto, "getOrInsert", weak_map_get_or_insert, 2);
        add_named_method(vm, proto, "getOrInsertComputed", weak_map_get_or_insert_computed, 2);
    }
    vm.heap.shapes.bump_all_proto_epochs();
    vm.exit_roots(base);
}

/// Installs `Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.
pub fn install_collections_builtins(vm: &mut Vm) {
    install_all(vm);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm::Realm;

    #[rustfmt::skip]
    fn eval(src: &str) -> Result<Value, crate::error::JsError> { let mut realm = Realm::new().expect("realm"); install_all(&mut realm.vm); let mut host = crate::DefaultHost; realm.eval_value(src, &mut host) }

    #[rustfmt::skip]
    fn eval_i32(src: &str) -> i32 { let v = eval(src).unwrap_or_else(|e| panic!("eval failed for {src}: {e}")); v.as_i32().unwrap_or_else(|| panic!("not i32: {src}")) }

    #[test]
    #[rustfmt::skip]
    fn map_order_and_same_value_zero() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1], ['b', 2]]); m.delete('a'); m.set('a', 3); const out = []; const it = m.keys(); let s = it.next(); while (!s.done) { out.push(s.value); s = it.next(); } return m.size === 2 && out.join(',') === 'b,a' && m.get('b') === 2 ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const m = new Map(); m.set(-0, 1); m.set(NaN, 2); const k = m.keys().next().value; return m.has(0) && m.has(NaN) && m.size === 2 && k === 0 && 1 / k === Infinity ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn iterators_observe_later_mutations() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1], ['b', 2], ['c', 3]]); const it = m.entries(); it.next(); m.delete('a'); m.set('d', 4); const out = []; let s = it.next(); while (!s.done) { out.push(s.value[0]); s = it.next(); } const set = new Set([1, 2, 3]); const si = set.values(); si.next(); set.delete(2); set.add(4); const sout = []; let t = si.next(); while (!t.done) { sout.push(t.value); t = si.next(); } return out.join(',') === 'b,c,d' && sout.join(',') === '3,4' ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const s = new Set([1]); const it = s.values(); it.next(); const done = it.next(); s.add(2); const again = it.next(); return done.done && again.done && again.value === undefined ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn set_algebra_group_by_and_errors() {
        assert_eq!(eval_i32("(() => { const s = new Set([1, 2, 2, -0, 0, NaN, NaN]); return s.size === 4 && s.has(0) && s.has(NaN) && s.delete(2) ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const a = new Set([1, 2, 3]); const b = new Set([2, 3, 4]); return a.union(b).size === 4 && a.intersection(b).size === 2 && a.difference(b).size === 1 && a.symmetricDifference(b).size === 2 && a.isSubsetOf(new Set([1, 2, 3, 4])) && a.isSupersetOf(new Set([1, 2])) && a.isDisjointFrom(new Set([5])) ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const g = Map.groupBy([1, 2, 3, 4], function (v) { return v % 2 === 0 ? 'even' : 'odd'; }); const e = g.get('even'); return g.size === 2 && e.length === 2 && e[0] === 2 ? 1 : 0; })()"), 1);
        assert_eq!(eval("new Map([1])").expect_err("non-entry").kind, ErrorKind::TypeError);
        assert_eq!(eval_i32("(() => { const s = new Set([1]); const it = { size: 1, has() { throw new Error('x'); }, keys() { return [1, 2].values(); } }; return [...s.symmetricDifference(it)].join(',') === '2' ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { let n = 0; const it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { n++; return {}; } }; } }; const add = Set.prototype.add; Set.prototype.add = function () { throw 7; }; let threw = false; try { new Set(it); } catch (e) { threw = e === 7; } Set.prototype.add = add; return threw && n === 1 ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn weak_collections_reject_primitive_keys() {
        assert_eq!(eval("new WeakMap().set(1, 2)").expect_err("primitive").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakSet().add('x')").expect_err("string").kind, ErrorKind::TypeError);
        assert_eq!(eval_i32("(() => { const k = {}; const wm = new WeakMap(); wm.set(k, 7); const ws = new WeakSet(); ws.add(k); const wr = new WeakRef(k); const fr = new FinalizationRegistry(function () {}); fr.register(k, 7, k); return wm.get(k) === 7 && wm.has(k) && ws.has(k) && wr.deref() === k && fr.unregister(k) && wm.get(1) === undefined ? 1 : 0; })()"), 1);
    }

    #[test]
    #[rustfmt::skip]
    fn iterator_results_and_symbol_iterator_alias() {
        assert_eq!(eval_i32("(() => { const m = new Map([[1, 2]]); const it = m.values(); const first = it.next(); const second = it.next(); return first.value === 2 && first.done === false && second.done === true && second.value === undefined ? 1 : 0; })()"), 1);
        let realm = Realm::new().expect("realm");
        let mut vm = realm.vm;
        install_all(&mut vm);
        let mut host = crate::DefaultHost;
        let map_atom = vm.atoms.intern("Map");
        let map_ctor = vm.global_binding(map_atom).expect("Map binding").value;
        let proto_atom = vm.atoms.intern("prototype");
        let proto = get_property(&mut vm, &mut host, map_ctor, proto_atom).expect("Map.prototype");
        let symbol_iter = get_property(&mut vm, &mut host, proto, Atom::from_symbol(weak::SYMBOL_ITERATOR)).expect("symbol iterator");
        assert!(is_callable_value(&vm, symbol_iter));
    }

    #[test]
    #[rustfmt::skip]
    fn map_and_weakmap_upsert_methods() {
        assert_eq!(eval_i32("(() => { const m = new Map([['a', 1]]); const added = m.getOrInsert('b', 2); const existing = m.getOrInsert('a', 9); const zero = m.getOrInsert(-0, 3); const computed = m.getOrInsertComputed('c', function (k) { return k + '!'; }); const skip = m.getOrInsertComputed('a', function () { return 0; }); let threw = false; try { m.getOrInsertComputed(1, 1); } catch (e) { threw = e instanceof TypeError; } let calls = 0; m.getOrInsertComputed('d', function () { m.set('d', 0); calls += 1; return 4; }); return added === 2 && existing === 1 && m.get(0) === 3 && zero === 3 && computed === 'c!' && skip === 1 && threw && m.get('d') === 4 && calls === 1 && m.size === 5 ? 1 : 0; })()"), 1);
        assert_eq!(eval_i32("(() => { const k = {}; const wm = new WeakMap(); const added = wm.getOrInsert(k, 5); const existing = wm.getOrInsert(k, 9); const computed = wm.getOrInsertComputed({}, function () { return 7; }); let keyArg; const sym = Symbol('s'); wm.getOrInsertComputed(sym, function (x) { keyArg = x; return 8; }); const s2 = Symbol('t'); wm.getOrInsert(s2, 9); const d = Object.getOwnPropertyDescriptor(Map.prototype, 'getOrInsert'); const wd = Object.getOwnPropertyDescriptor(WeakMap.prototype, 'getOrInsertComputed'); return added === 5 && existing === 5 && computed === 7 && keyArg === sym && wm.get(sym) === 8 && wm.get(s2) === 9 && d.writable && !d.enumerable && d.configurable && Map.prototype.getOrInsert.name === 'getOrInsert' && Map.prototype.getOrInsert.length === 2 && WeakMap.prototype.getOrInsertComputed.name === 'getOrInsertComputed' && WeakMap.prototype.getOrInsertComputed.length === 2 && wd.writable && !wd.enumerable && wd.configurable ? 1 : 0; })()"), 1);
        assert_eq!(eval("new Map().getOrInsertComputed(1, 1)").expect_err("callback").kind, ErrorKind::TypeError);
        assert_eq!(eval("new Map().getOrInsert.call(new WeakMap(), 1, 2)").expect_err("receiver").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakMap().getOrInsert(1, 2)").expect_err("weak key").kind, ErrorKind::TypeError);
        assert_eq!(eval("new WeakMap().getOrInsertComputed(Symbol.for('x'), function () {})").expect_err("registered").kind, ErrorKind::TypeError);
    }
}
