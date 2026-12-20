// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared collection helpers plus `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.

use crate::atom::Atom;
use crate::builtins::collections_ops::same_value_zero;
use crate::builtins::{FALSE, R, TRUE, arg, ctor, err, fresh_object, make_array_owned, to_bool};
use crate::error::{ErrorKind, JsError};
use crate::heap::{
    FinalizationRegistration, FinalizationRegistryData, FLAG_IS_PROTO, ObjHeader, ObjectKind,
    SlabClass, WeakMapData, WeakRefData, WeakSetData,
};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_element, get_property, set_property};

pub(crate) type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Sink<'a, 'b> = dyn FnMut(&mut Vm, Host<'_>, Value) -> R<()> + 'a;

pub(super) const SYMBOL_ITERATOR: SymbolId = SymbolId(0);
pub(super) const HIDDEN_TARGET: &str = "__ksCollTarget";
pub(super) const HIDDEN_INDEX: &str = "__ksCollIndex";
pub(super) const HIDDEN_ITER_PROTO: &str = "__ksCollIterProto";
const HIDDEN_CLEANUP: &str = "__ksCollCleanup";
pub(super) const METHOD_FLAGS: PropertyFlags =
    PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
pub(super) const ACCESSOR_FLAGS: PropertyFlags =
    PropertyFlags::ACCESSOR.union(PropertyFlags::CONFIGURABLE);
pub(super) const MAP_KEYS: u32 = 0;
pub(super) const MAP_VALUES: u32 = 1;
pub(super) const MAP_ENTRIES: u32 = 2;
pub(super) const SET_VALUES: u32 = 3;
pub(super) const SET_ENTRIES: u32 = 4;

fn bool_value(flag: bool) -> Value {
    if flag { TRUE } else { FALSE }
}

fn intern_utf16(vm: &mut Vm, units: &[u16]) -> Value {
    let id = if units.len() == 1 && units[0] <= 0xFF {
        vm.heap.strings.intern_latin1(&[units[0] as u8])
    } else {
        vm.heap.strings.intern_utf16(units)
    };
    Value::from_string(id)
}

fn alloc_dict_object(
    vm: &mut Vm,
    kind: ObjectKind,
    proto: Option<ObjectId>,
    dict: DictObject,
    is_proto: bool,
) -> ObjectId {
    let raw = vm.heap.dicts.alloc_raw(dict);
    let mut header = ObjHeader::new(kind);
    header.shape = ShapeId::DICT;
    header.aux = raw;
    header.proto = proto;
    if is_proto {
        header.flags |= FLAG_IS_PROTO;
    }
    vm.rooted_alloc_object(SlabClass::Class3, header)
}

pub(super) fn create_dict_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    alloc_dict_object(vm, ObjectKind::Ordinary, proto, DictObject::new(), true)
}

fn dict_raw(vm: &Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    (header.shape == ShapeId::DICT).then_some(header.aux)
}

pub(super) fn set_dict_entry(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) {
    if let Some(raw) = dict_raw(vm, id)
        && let Some(dict) = vm.heap.dicts.get_raw_mut(raw)
    {
        dict.insert(atom, flags, value, Value::UNDEFINED);
    }
}

pub(super) fn get_dict_value(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let raw = dict_raw(vm, id)?;
    vm.heap
        .dicts
        .get_raw(raw)
        .and_then(|dict| dict.get(atom))
        .map(|e| e.value)
}

pub(super) fn update_dict_value(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value) {
    if let Some(raw) = dict_raw(vm, id)
        && let Some(dict) = vm.heap.dicts.get_raw_mut(raw)
        && let Some(entry) = dict.get_mut(atom)
    {
        entry.value = value;
    }
}

pub(super) fn define_method(vm: &mut Vm, target: ObjectId, atom: Atom, func: NativeFnPtr) -> Value {
    let name = if atom.is_symbol() {
        vm.atoms.intern("[Symbol.iterator]")
    } else {
        atom
    };
    let native = vm.register_native(name, func);
    set_dict_entry(vm, target, atom, METHOD_FLAGS, native);
    native
}

pub(super) fn this_payload(
    vm: &Vm,
    this: Value,
    kind: ObjectKind,
    message: &'static str,
) -> R<u32> {
    this.as_object()
        .filter(|&id| vm.heap.kind_of(id) == kind)
        .map(|id| vm.heap.header(id).payload as u32)
        .ok_or_else(|| err(ErrorKind::TypeError, message))
}

pub(super) fn is_callable_value(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(
        header.kind,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
    ) || (header.kind == ObjectKind::Host && header.flags & crate::heap::FLAG_CALLABLE != 0)
}

pub(super) fn require_new(vm: &Vm, this: Value, name: &str) -> R<()> {
    let ok = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if ok {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, &format!("{name} requires 'new'")))
}

pub(super) fn global_proto(vm: &mut Vm, host: Host<'_>, name: &str) -> R<ObjectId> {
    let atom = vm.atoms.intern(name);
    let ctor = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .ok_or_else(|| err(ErrorKind::TypeError, "constructor missing"))?;
    let proto_atom = vm.atoms.intern("prototype");
    let proto = get_property(vm, host, ctor, proto_atom)?;
    proto
        .as_object()
        .ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))
}

pub(super) fn current_iterator_symbol(vm: &mut Vm, host: Host<'_>) -> SymbolId {
    let symbol_atom = vm.atoms.intern("Symbol");
    let Some(binding) = vm.global_binding(symbol_atom) else {
        return SYMBOL_ITERATOR;
    };
    let atom = vm.atoms.intern("iterator");
    get_property(vm, host, binding.value, atom)
        .ok()
        .and_then(|v| v.as_symbol())
        .unwrap_or(SYMBOL_ITERATOR)
}

fn iterator_method(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    let primary = get_property(vm, host, value, Atom::from_symbol(SYMBOL_ITERATOR))?;
    if !primary.is_undefined() {
        return Ok(primary);
    }
    let alt = current_iterator_symbol(vm, host);
    if alt == SYMBOL_ITERATOR {
        return Ok(Value::UNDEFINED);
    }
    get_property(vm, host, value, Atom::from_symbol(alt))
}

pub(super) fn canonical_key(key: Value) -> Value {
    match key.as_f64() {
        Some(number) if number == 0.0 && number.is_sign_negative() => Value::from_i32(0),
        _ => key,
    }
}

pub(super) fn map_find_index(vm: &Vm, payload: u32, key: Value) -> Option<usize> {
    let data = vm.heap.maps.get_raw(payload)?;
    data.entries
        .iter()
        .position(|&(stored, _)| !stored.is_empty() && same_value_zero(stored, key, &vm.heap))
}

pub(super) fn map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    let key = canonical_key(key);
    if let Some(pos) = map_find_index(vm, payload, key) {
        if let Some(data) = vm.heap.maps.get_raw_mut(payload)
            && let Some(entry) = data.entries.get_mut(pos)
        {
            entry.1 = value;
        }
        return;
    }
    if let Some(data) = vm.heap.maps.get_raw_mut(payload) {
        data.entries.push((key, value));
    }
}

pub(super) fn map_remove(vm: &mut Vm, payload: u32, key: Value) -> bool {
    let Some(pos) = map_find_index(vm, payload, key) else {
        return false;
    };
    if let Some(data) = vm.heap.maps.get_raw_mut(payload)
        && let Some(entry) = data.entries.get_mut(pos)
    {
        *entry = (Value::EMPTY, Value::EMPTY);
    }
    true
}

pub(super) fn map_live_count(vm: &Vm, payload: u32) -> usize {
    vm.heap.maps.get_raw(payload).map_or(0, |d| {
        d.entries
            .iter()
            .filter(|(stored, _)| !stored.is_empty())
            .count()
    })
}

pub(super) fn set_find_index(vm: &Vm, payload: u32, value: Value) -> Option<usize> {
    let data = vm.heap.sets.get_raw(payload)?;
    data.entries
        .iter()
        .position(|&stored| !stored.is_empty() && same_value_zero(stored, value, &vm.heap))
}

pub(super) fn set_add_value(vm: &mut Vm, payload: u32, value: Value) {
    let value = canonical_key(value);
    if set_find_index(vm, payload, value).is_some() {
        return;
    }
    if let Some(data) = vm.heap.sets.get_raw_mut(payload) {
        data.entries.push(value);
    }
}

pub(super) fn set_remove_value(vm: &mut Vm, payload: u32, value: Value) -> bool {
    let Some(pos) = set_find_index(vm, payload, value) else {
        return false;
    };
    if let Some(data) = vm.heap.sets.get_raw_mut(payload)
        && let Some(entry) = data.entries.get_mut(pos)
    {
        *entry = Value::EMPTY;
    }
    true
}

pub(super) fn set_live_count(vm: &Vm, payload: u32) -> usize {
    vm.heap.sets.get_raw(payload).map_or(0, |d| {
        d.entries.iter().filter(|value| !value.is_empty()).count()
    })
}

pub(super) fn set_live_values(vm: &Vm, payload: u32) -> Vec<Value> {
    vm.heap.sets.get_raw(payload).map_or_else(Vec::new, |d| {
        d.entries
            .iter()
            .copied()
            .filter(|value| !value.is_empty())
            .collect()
    })
}

fn apply_value(vm: &mut Vm, host: Host<'_>, value: Value, f: &mut Sink<'_, '_>) -> R<()> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let outcome = f(vm, host, value);
    vm.exit_roots(base);
    outcome
}

fn for_each_string(
    vm: &mut Vm,
    host: Host<'_>,
    id: crate::value::StringId,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    let units = vm.heap.strings.code_units(id);
    let mut index = 0usize;
    while index < units.len() {
        let lead = units[index];
        let trail = units.get(index + 1).copied().unwrap_or(0);
        let pair = (0xD800..=0xDBFF).contains(&lead) && (0xDC00..=0xDFFF).contains(&trail);
        let step = if pair { 2 } else { 1 };
        let value = intern_utf16(vm, &units[index..index + step]);
        index += step;
        apply_value(vm, host, value, f)?;
    }
    Ok(())
}

fn for_each_array(vm: &mut Vm, host: Host<'_>, id: ObjectId, f: &mut Sink<'_, '_>) -> R<()> {
    let mut index = 0u32;
    while index < crate::builtins::array_len(vm, id) {
        let value = crate::builtins::array_get(vm, id, index);
        index += 1;
        apply_value(vm, host, value, f)?;
    }
    Ok(())
}

fn for_each_live(
    vm: &mut Vm,
    host: Host<'_>,
    is_map: bool,
    payload: u32,
    f: &mut Sink<'_, '_>,
) -> R<()> {
    let mut index = 0usize;
    loop {
        let value = if is_map {
            let entry = vm
                .heap
                .maps
                .get_raw(payload)
                .and_then(|d| d.entries.get(index))
                .copied();
            match entry {
                Some((key, value)) if !key.is_empty() => {
                    Some(make_array_owned(vm, vec![key, value])?)
                }
                Some(_) => None,
                None => return Ok(()),
            }
        } else {
            match vm
                .heap
                .sets
                .get_raw(payload)
                .and_then(|d| d.entries.get(index))
                .copied()
            {
                Some(value) if !value.is_empty() => Some(value),
                Some(_) => None,
                None => return Ok(()),
            }
        };
        index += 1;
        if let Some(value) = value {
            apply_value(vm, host, value, f)?;
        }
    }
}

#[rustfmt::skip]
pub(super) fn close_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value) -> R<()> {
    if iterator.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator is not an object")); }
    let atom = vm.atoms.intern("return");
    let ret = get_property(vm, host, iterator, atom)?;
    if ret.is_undefined() || ret.is_null() { return Ok(()); }
    if !is_callable_value(vm, ret) { return Err(err(ErrorKind::TypeError, "iterator return is not callable")); }
    let result = vm.call_value(ret, iterator, &[], host)?;
    if result.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator return result is not object")); }
    Ok(())
}
#[rustfmt::skip]
fn close_on_error(vm: &mut Vm, host: Host<'_>, iterator: Value, error: JsError) -> JsError {
    let thrown = vm.take_thrown_value(&error);
    let base = vm.enter_roots();
    if let Some(value) = thrown { vm.root_temp(value); }
    let _ = close_iterator(vm, host, iterator);
    vm.clear_pending_thrown();
    if let Some(value) = thrown { vm.record_thrown_value(error.clone(), value); }
    vm.exit_roots(base);
    error
}
#[rustfmt::skip]
pub(super) fn iterator_next(vm: &mut Vm, host: Host<'_>, iterator: Value) -> R<Value> {
    let atom = vm.atoms.intern("next");
    let next = get_property(vm, host, iterator, atom)?;
    if !is_callable_value(vm, next) { return Err(err(ErrorKind::TypeError, "iterator next is not callable")); }
    Ok(next)
}
#[rustfmt::skip]
pub(super) fn iterator_step_value(vm: &mut Vm, host: Host<'_>, iterator: Value, next: Value) -> R<Option<Value>> {
    let result = vm.call_value(next, iterator, &[], host)?;
    if result.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator result is not object")); }
    let done_atom = vm.atoms.intern("done");
    let done = get_property(vm, host, result, done_atom)?;
    if to_bool(vm, done) { return Ok(None); }
    let value_atom = vm.atoms.intern("value");
    Ok(Some(get_property(vm, host, result, value_atom)?))
}
#[rustfmt::skip]
pub(super) fn for_each_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value, f: &mut Sink<'_, '_>) -> R<()> {
    if iterator.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator is not an object")); }
    let base = vm.enter_roots();
    vm.root_temp(iterator);
    let outcome = (|| -> R<()> {
        let next = iterator_next(vm, host, iterator)?;
        loop {
            let Some(value) = iterator_step_value(vm, host, iterator, next)? else { return Ok(()); };
            let item_base = vm.enter_roots();
            vm.root_temp(value);
            let step = f(vm, host, value);
            vm.exit_roots(item_base);
            if let Err(error) = step { return Err(close_on_error(vm, host, iterator, error)); }
        }
    })();
    vm.exit_roots(base);
    outcome
}

pub(crate) fn for_each_iterable(
    vm: &mut Vm,
    host: Host<'_>,
    iterable: Value,
    mut f: impl FnMut(&mut Vm, Host<'_>, Value) -> R<()>,
) -> R<()> {
    if iterable.is_undefined() || iterable.is_null() {
        return Ok(());
    }
    if let Some(id) = iterable.as_string() {
        return for_each_string(vm, host, id, &mut f);
    }
    let Some(id) = iterable.as_object() else {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    };
    let kind = vm.heap.kind_of(id);
    match kind {
        ObjectKind::Array => return for_each_array(vm, host, id, &mut f),
        ObjectKind::Map | ObjectKind::Set => {
            let payload = vm.heap.header(id).payload as u32;
            return for_each_live(vm, host, kind == ObjectKind::Map, payload, &mut f);
        }
        _ => {}
    }
    let iter_fn = iterator_method(vm, host, iterable)?;
    if !is_callable_value(vm, iter_fn) {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    let iterator = vm.call_value(iter_fn, iterable, &[], host)?;
    for_each_iterator(vm, host, iterator, &mut f)
}

pub(super) fn iter_result(vm: &mut Vm, host: Host<'_>, value: Value, done: bool) -> R<Value> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class2,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let result = Value::from_object(id);
    vm.root_temp(result);
    let value_atom = vm.atoms.intern("value");
    let done_atom = vm.atoms.intern("done");
    let outcome = (|| -> R<Value> {
        let _ = set_property(vm, host, result, value_atom, value, false)?;
        let _ = set_property(vm, host, result, done_atom, bool_value(done), false)?;
        Ok(result)
    })();
    vm.exit_roots(base);
    outcome
}

fn can_be_held_weakly(vm: &Vm, value: Value) -> bool {
    if value.as_object().is_some() {
        return true;
    }
    let Some(id) = value.as_symbol() else {
        return false;
    };
    match vm.heap.symbol(id) {
        Some(data) => !data.registered,
        None => id.is_well_known(),
    }
}

fn weak_key_live(vm: &Vm, value: Value) -> bool {
    if let Some(id) = value.as_object() {
        return vm.heap.is_live(id);
    }
    if let Some(id) = value.as_symbol() {
        if !id.is_gc_managed() {
            return true;
        }
        return vm.heap.symbol(id).is_some();
    }
    false
}

fn weak_key_error() -> crate::error::JsError {
    err(
        ErrorKind::TypeError,
        "Invalid value used as weak collection key",
    )
}

#[rustfmt::skip]
fn prune_weak_map(vm: &mut Vm, payload: u32) {
    let dead: Vec<usize> = vm.heap.weak_maps.get_raw(payload).map_or_else(Vec::new, |d| d.entries.iter().enumerate().filter(|(_, (k, _))| !weak_key_live(vm, *k)).map(|(i, _)| i).collect());
    if let Some(d) = vm.heap.weak_maps.get_raw_mut(payload) { for &i in dead.iter().rev() { d.entries.remove(i); } }
}
#[rustfmt::skip]
fn prune_weak_set(vm: &mut Vm, payload: u32) {
    let dead: Vec<usize> = vm.heap.weak_sets.get_raw(payload).map_or_else(Vec::new, |d| d.entries.iter().enumerate().filter(|(_, v)| !weak_key_live(vm, **v)).map(|(i, _)| i).collect());
    if let Some(d) = vm.heap.weak_sets.get_raw_mut(payload) { for &i in dead.iter().rev() { d.entries.remove(i); } }
}

fn weak_map_find(vm: &Vm, payload: u32, key: Value) -> Option<usize> {
    let data = vm.heap.weak_maps.get_raw(payload)?;
    data.entries
        .iter()
        .position(|&(stored, _)| same_value_zero(stored, key, &vm.heap))
}

fn weak_set_find(vm: &Vm, payload: u32, value: Value) -> Option<usize> {
    let data = vm.heap.weak_sets.get_raw(payload)?;
    data.entries
        .iter()
        .position(|&stored| same_value_zero(stored, value, &vm.heap))
}

fn weak_map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    if let Some(pos) = weak_map_find(vm, payload, key) {
        if let Some(data) = vm.heap.weak_maps.get_raw_mut(payload)
            && let Some(entry) = data.entries.get_mut(pos)
        {
            entry.1 = value;
        }
        return;
    }
    if let Some(data) = vm.heap.weak_maps.get_raw_mut(payload) {
        data.entries.push((key, value));
    }
}

fn alloc_weak_map(vm: &mut Vm, proto: ObjectId) -> Value {
    let raw = vm.heap.weak_maps.alloc_raw(WeakMapData::default());
    let mut header = ObjHeader::new(ObjectKind::WeakMap);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

fn alloc_weak_set(vm: &mut Vm, proto: ObjectId) -> Value {
    let raw = vm.heap.weak_sets.alloc_raw(WeakSetData::default());
    let mut header = ObjHeader::new(ObjectKind::WeakSet);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

fn weak_map_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakMap")?;
    let proto = global_proto(vm, host, "WeakMap")?;
    let base = vm.enter_roots();
    let map = alloc_weak_map(vm, proto);
    vm.root_temp(map);
    let Some(map_id) = map.as_object() else {
        vm.exit_roots(base);
        return Err(err(ErrorKind::InternalError, "WeakMap allocation failed"));
    };
    let payload = vm.heap.header(map_id).payload as u32;
    let outcome = for_each_iterable(vm, host, arg(args, 0), |vm, host, entry| {
        if entry.as_object().is_none() {
            return Err(err(
                ErrorKind::TypeError,
                "Iterator value is not an entry object",
            ));
        }
        let key = get_element(vm, host, entry, Value::from_i32(0))?;
        let value = get_element(vm, host, entry, Value::from_i32(1))?;
        if !can_be_held_weakly(vm, key) {
            return Err(weak_key_error());
        }
        let inner = vm.enter_roots();
        vm.root_temp(key);
        vm.root_temp(value);
        weak_map_store(vm, payload, key, value);
        vm.exit_roots(inner);
        Ok(())
    });
    let result = match outcome {
        Ok(()) => Ok(map),
        Err(error) => Err(error),
    };
    vm.exit_roots(base);
    result
}

fn weak_map_get(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakMap,
        "WeakMap method on non-WeakMap",
    )?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Ok(Value::UNDEFINED);
    }
    prune_weak_map(vm, payload);
    let Some(pos) = weak_map_find(vm, payload, key) else {
        return Ok(Value::UNDEFINED);
    };
    Ok(vm
        .heap
        .weak_maps
        .get_raw(payload)
        .and_then(|d| d.entries.get(pos))
        .map_or(Value::UNDEFINED, |&(_, value)| value))
}

fn weak_map_set(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakMap,
        "WeakMap method on non-WeakMap",
    )?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Err(weak_key_error());
    }
    prune_weak_map(vm, payload);
    weak_map_store(vm, payload, key, arg(args, 1));
    Ok(this)
}

fn weak_map_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakMap,
        "WeakMap method on non-WeakMap",
    )?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Ok(FALSE);
    }
    prune_weak_map(vm, payload);
    Ok(bool_value(weak_map_find(vm, payload, key).is_some()))
}

fn weak_map_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakMap,
        "WeakMap method on non-WeakMap",
    )?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Ok(FALSE);
    }
    prune_weak_map(vm, payload);
    let Some(pos) = weak_map_find(vm, payload, key) else {
        return Ok(FALSE);
    };
    if let Some(data) = vm.heap.weak_maps.get_raw_mut(payload) {
        data.entries.remove(pos);
    }
    Ok(TRUE)
}

fn weak_set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakSet")?;
    let proto = global_proto(vm, host, "WeakSet")?;
    let base = vm.enter_roots();
    let set = alloc_weak_set(vm, proto);
    vm.root_temp(set);
    let Some(set_id) = set.as_object() else {
        vm.exit_roots(base);
        return Err(err(ErrorKind::InternalError, "WeakSet allocation failed"));
    };
    let payload = vm.heap.header(set_id).payload as u32;
    let outcome = for_each_iterable(vm, host, arg(args, 0), |vm, _, value| {
        if !can_be_held_weakly(vm, value) {
            return Err(weak_key_error());
        }
        let inner = vm.enter_roots();
        vm.root_temp(value);
        add_weak_set_value(vm, payload, value);
        vm.exit_roots(inner);
        Ok(())
    });
    let result = match outcome {
        Ok(()) => Ok(set),
        Err(error) => Err(error),
    };
    vm.exit_roots(base);
    result
}

fn add_weak_set_value(vm: &mut Vm, payload: u32, value: Value) {
    prune_weak_set(vm, payload);
    if weak_set_find(vm, payload, value).is_some() {
        return;
    }
    if let Some(data) = vm.heap.weak_sets.get_raw_mut(payload) {
        data.entries.push(value);
    }
}

fn weak_set_add(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakSet,
        "WeakSet method on non-WeakSet",
    )?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Err(weak_key_error());
    }
    add_weak_set_value(vm, payload, value);
    Ok(this)
}

fn weak_set_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakSet,
        "WeakSet method on non-WeakSet",
    )?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Ok(FALSE);
    }
    prune_weak_set(vm, payload);
    Ok(bool_value(weak_set_find(vm, payload, value).is_some()))
}

fn weak_set_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakSet,
        "WeakSet method on non-WeakSet",
    )?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Ok(FALSE);
    }
    prune_weak_set(vm, payload);
    let Some(pos) = weak_set_find(vm, payload, value) else {
        return Ok(FALSE);
    };
    if let Some(data) = vm.heap.weak_sets.get_raw_mut(payload) {
        data.entries.remove(pos);
    }
    Ok(TRUE)
}

fn weak_ref_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakRef")?;
    let target = arg(args, 0);
    if !can_be_held_weakly(vm, target) {
        return Err(err(ErrorKind::TypeError, "Invalid target for WeakRef"));
    }
    let proto = global_proto(vm, host, "WeakRef")?;
    let base = vm.enter_roots();
    vm.root_temp(target);
    let raw = vm.heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(target),
    });
    let mut header = ObjHeader::new(ObjectKind::WeakRef);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    vm.exit_roots(base);
    Ok(Value::from_object(id))
}

fn weak_ref_deref(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::WeakRef,
        "WeakRef method on non-WeakRef",
    )?;
    let Some(value) = vm.heap.weak_refs.get_raw(payload).and_then(|d| d.target) else {
        return Ok(Value::UNDEFINED);
    };
    vm.heap.keep_alive_until_job_end(value);
    Ok(value)
}

fn finalization_registry_ctor(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    require_new(vm, this, "FinalizationRegistry")?;
    let callback = arg(args, 0);
    if !is_callable_value(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "FinalizationRegistry cleanup not callable",
        ));
    }
    let proto = global_proto(vm, host, "FinalizationRegistry")?;
    let base = vm.enter_roots();
    vm.root_temp(callback);
    let mut dict = DictObject::new();
    let cleanup_atom = vm.atoms.intern(HIDDEN_CLEANUP);
    dict.insert(
        cleanup_atom,
        PropertyFlags::NONE,
        callback,
        Value::UNDEFINED,
    );
    let dict_raw = vm.heap.dicts.alloc_raw(dict);
    let payload_raw = vm
        .heap
        .finalization_registries
        .alloc_raw(FinalizationRegistryData::default());
    let mut header = ObjHeader::new(ObjectKind::FinalizationRegistry);
    header.shape = ShapeId::DICT;
    header.aux = dict_raw;
    header.payload = u64::from(payload_raw);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    vm.exit_roots(base);
    Ok(Value::from_object(id))
}

fn finalization_register(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::FinalizationRegistry,
        "FinalizationRegistry method on non-FinalizationRegistry",
    )?;
    let target = arg(args, 0);
    if !can_be_held_weakly(vm, target) {
        return Err(err(
            ErrorKind::TypeError,
            "Invalid target for FinalizationRegistry",
        ));
    }
    let held = arg(args, 1);
    if Value::same_value(target, held) {
        return Err(err(ErrorKind::TypeError, "target and holdings must differ"));
    }
    let token = arg(args, 2);
    if !token.is_undefined() && !can_be_held_weakly(vm, token) {
        return Err(err(ErrorKind::TypeError, "Invalid unregisterToken"));
    }
    if let Some(data) = vm.heap.finalization_registries.get_raw_mut(payload) {
        data.registrations.push(FinalizationRegistration {
            target,
            held,
            unregister_token: token,
        });
    }
    Ok(Value::UNDEFINED)
}

fn finalization_unregister(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::FinalizationRegistry,
        "FinalizationRegistry method on non-FinalizationRegistry",
    )?;
    let token = arg(args, 0);
    if !can_be_held_weakly(vm, token) {
        return Err(err(ErrorKind::TypeError, "Invalid unregisterToken"));
    }
    let Some(data) = vm.heap.finalization_registries.get_raw_mut(payload) else {
        return Ok(FALSE);
    };
    let before = data.registrations.len();
    data.registrations
        .retain(|r| !Value::same_value_zero(r.unregister_token, token));
    Ok(bool_value(data.registrations.len() < before))
}

fn install_proto_methods(
    vm: &mut Vm,
    proto: ObjectId,
    ctor_value: Value,
    methods: &[(&str, NativeFnPtr)],
) {
    for &(name, func) in methods {
        let atom = vm.atoms.intern(name);
        define_method(vm, proto, atom, func);
    }
    let atom = vm.atoms.intern("constructor");
    set_dict_entry(vm, proto, atom, METHOD_FLAGS, ctor_value);
}

pub(super) fn install(vm: &mut Vm, host: Host<'_>) {
    let object_proto = vm.intrinsics.object_proto;
    let weak_map_proto = create_dict_proto(vm, object_proto);
    vm.root_temp(Value::from_object(weak_map_proto));
    let weak_set_proto = create_dict_proto(vm, object_proto);
    vm.root_temp(Value::from_object(weak_set_proto));
    let weak_ref_proto = create_dict_proto(vm, object_proto);
    vm.root_temp(Value::from_object(weak_ref_proto));
    let fin_proto = create_dict_proto(vm, object_proto);
    vm.root_temp(Value::from_object(fin_proto));
    let weak_map_ctor_value = ctor(vm, host, "WeakMap", weak_map_ctor, Some(weak_map_proto));
    vm.root_temp(weak_map_ctor_value);
    let weak_set_ctor_value = ctor(vm, host, "WeakSet", weak_set_ctor, Some(weak_set_proto));
    vm.root_temp(weak_set_ctor_value);
    let weak_ref_ctor_value = ctor(vm, host, "WeakRef", weak_ref_ctor, Some(weak_ref_proto));
    vm.root_temp(weak_ref_ctor_value);
    let fin_ctor_value = ctor(
        vm,
        host,
        "FinalizationRegistry",
        finalization_registry_ctor,
        Some(fin_proto),
    );
    vm.root_temp(fin_ctor_value);
    install_proto_methods(
        vm,
        weak_map_proto,
        weak_map_ctor_value,
        &[
            ("get", weak_map_get),
            ("set", weak_map_set),
            ("has", weak_map_has),
            ("delete", weak_map_delete),
        ],
    );
    install_proto_methods(
        vm,
        weak_set_proto,
        weak_set_ctor_value,
        &[
            ("add", weak_set_add),
            ("has", weak_set_has),
            ("delete", weak_set_delete),
        ],
    );
    install_proto_methods(
        vm,
        weak_ref_proto,
        weak_ref_ctor_value,
        &[("deref", weak_ref_deref)],
    );
    install_proto_methods(
        vm,
        fin_proto,
        fin_ctor_value,
        &[
            ("register", finalization_register),
            ("unregister", finalization_unregister),
        ],
    );
}
