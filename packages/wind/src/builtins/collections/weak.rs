// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared collection helpers plus `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.

use crate::atom::Atom;
use super::iterable_fast::{
    array_fast_path_ok, capture_array_iterator_originals, for_each_array, for_each_string,
    string_fast_path_ok,
};
use crate::builtins::{FALSE, R, TRUE, arg, ctor, err, fresh_object, to_bool};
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
pub(super) type Sink<'a, 'b> = dyn FnMut(&mut Vm, Host<'_>, Value) -> R<()> + 'a;

pub(super) const SYMBOL_ITERATOR: SymbolId = SymbolId(0);
pub(super) const HIDDEN_TARGET: &str = "\0ksCollTarget";
pub(super) const HIDDEN_INDEX: &str = "\0ksCollIndex";
pub(super) const HIDDEN_ITER_PROTO: &str = "\0ksCollIterProto";

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

pub(super) fn hidden_slot_atom(vm: &mut Vm, name: &str) -> Atom {
    let raw = vm.atoms.intern(name);
    Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}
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
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw)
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
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(raw)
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

pub(super) fn ctor_proto(vm: &mut Vm, host: Host<'_>, this: Value, name: &str) -> R<ObjectId> {
    let proto_atom = vm.atoms.intern("prototype");
    if let Some(id) = get_property(vm, host, this, proto_atom)?.as_object() {
        return Ok(id);
    }
    global_proto(vm, host, name)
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
        if string_fast_path_ok(vm) {
            return for_each_string(vm, host, id, &mut f);
        }
    } else if let Some(id) = iterable.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
        && array_fast_path_ok(vm, id)
    {
        return for_each_array(vm, host, id, &mut f);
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

fn weak_key_error() -> crate::error::JsError {
    err(
        ErrorKind::TypeError,
        "Invalid value used as weak collection key",
    )
}

pub(super) fn weak_map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    if let Some(mut data) = vm.heap.weak_maps.get_raw_mut(payload) {
        data.entries.insert(key, value);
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
    let proto = ctor_proto(vm, host, this, "WeakMap")?;
    let base = vm.enter_roots();
    let map = alloc_weak_map(vm, proto);
    vm.root_temp(map);
    let outcome = (|| -> R<()> {
        let iterable = arg(args, 0);
        if iterable.is_undefined() || iterable.is_null() {
            return Ok(());
        }
        let adder_atom = vm.atoms.intern("set");
        let adder = get_property(vm, host, map, adder_atom)?;
        if !is_callable_value(vm, adder) {
            return Err(err(
                ErrorKind::TypeError,
                "WeakMap set method is not callable",
            ));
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
    let data = vm.heap.weak_maps.get_raw(payload);
    let value = data.and_then(|data| data.entries.get(&key).copied());
    Ok(value.unwrap_or(Value::UNDEFINED))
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
    let data = vm.heap.weak_maps.get_raw(payload);
    Ok(bool_value(
        data.is_some_and(|data| data.entries.contains_key(&key)),
    ))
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
    let data = vm.heap.weak_maps.get_raw_mut(payload);
    let removed = data.and_then(|mut data| data.entries.remove(&key));
    Ok(bool_value(removed.is_some()))
}

fn weak_set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakSet")?;
    let proto = ctor_proto(vm, host, this, "WeakSet")?;
    let base = vm.enter_roots();
    let set = alloc_weak_set(vm, proto);
    vm.root_temp(set);
    let outcome = (|| -> R<()> {
        let iterable = arg(args, 0);
        if iterable.is_undefined() || iterable.is_null() {
            return Ok(());
        }
        let adder_atom = vm.atoms.intern("add");
        let adder = get_property(vm, host, set, adder_atom)?;
        if !is_callable_value(vm, adder) {
            return Err(err(
                ErrorKind::TypeError,
                "WeakSet add method is not callable",
            ));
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

fn add_weak_set_value(vm: &mut Vm, payload: u32, value: Value) {
    if let Some(mut data) = vm.heap.weak_sets.get_raw_mut(payload) {
        data.entries.insert(value);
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
    let data = vm.heap.weak_sets.get_raw(payload);
    Ok(bool_value(
        data.is_some_and(|data| data.entries.contains(&value)),
    ))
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
    let data = vm.heap.weak_sets.get_raw_mut(payload);
    Ok(bool_value(
        data.is_some_and(|mut data| data.entries.remove(&value)),
    ))
}

fn weak_ref_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakRef")?;
    let target = arg(args, 0);
    if !can_be_held_weakly(vm, target) {
        return Err(err(ErrorKind::TypeError, "Invalid target for WeakRef"));
    }
    let proto = ctor_proto(vm, host, this, "WeakRef")?;
    vm.keep_for_job(target);
    let raw = vm.heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(target),
    });
    let mut header = ObjHeader::new(ObjectKind::WeakRef);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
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
    vm.keep_for_job(value);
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
    let proto = ctor_proto(vm, host, this, "FinalizationRegistry")?;
    let base = vm.enter_roots();
    vm.root_temp(callback);
    let payload_raw = vm
        .heap
        .finalization_registries
        .alloc_raw(FinalizationRegistryData {
            cleanup: callback,
            ..FinalizationRegistryData::default()
        });
    let mut header = ObjHeader::new(ObjectKind::FinalizationRegistry);
    header.payload = u64::from(payload_raw);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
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
    if let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) {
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
    let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) else {
        return Ok(FALSE);
    };
    let before = data.registrations.len() + data.ready.len();
    let keep = |r: &FinalizationRegistration| !Value::same_value_zero(r.unregister_token, token);
    data.registrations.retain(keep);
    data.ready.retain(keep);
    Ok(bool_value(
        data.registrations.len() + data.ready.len() < before,
    ))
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
    capture_array_iterator_originals(vm, host);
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
    let prototype_atom = vm.atoms.intern("prototype");
    for &(ctor_value, proto_id) in &[
        (weak_map_ctor_value, weak_map_proto),
        (weak_set_ctor_value, weak_set_proto),
        (weak_ref_ctor_value, weak_ref_proto),
        (fin_ctor_value, fin_proto),
    ] {
        if let Some(id) = ctor_value.as_object() {
            let _ = crate::builtins::object::define_data(
                vm,
                id,
                prototype_atom,
                Value::from_object(proto_id),
                PropertyFlags::NONE,
            );
        }
    }
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let weak_ref_tag = crate::builtins::sval(vm, "WeakRef");
    let _ = crate::builtins::object::define_data(
        vm,
        weak_ref_proto,
        tag_atom,
        weak_ref_tag,
        PropertyFlags::CONFIGURABLE,
    );
    let fin_tag = crate::builtins::sval(vm, "FinalizationRegistry");
    let _ = crate::builtins::object::define_data(
        vm,
        fin_proto,
        tag_atom,
        fin_tag,
        PropertyFlags::CONFIGURABLE,
    );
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
    if vm.proposals {
        install_proto_methods(
            vm,
            fin_proto,
            fin_ctor_value,
            &[("cleanupSome", super::finalization::cleanup_some)],
        );
    }
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn constructors_read_new_target_prototype_before_arguments() {
        let rows: &[(&str, &str)] = &[
            (
                "class M extends Map { set(k,v){ return super.set(k,v*2) } }; var m=new M([[1,2]]); [m.get(1), m instanceof M, Object.getPrototypeOf(m)===M.prototype].join()",
                "4,true,true",
            ),
            (
                "class S extends Set { add(v){ return super.add(v*2) } }; var s=new S([1]); s.has(2)",
                "true",
            ),
            (
                "class W extends WeakMap { set(k,v){ return super.set(k,v*2) } }; var k={}; var m=new W([[k,2]]); m.get(k)",
                "4",
            ),
            (
                "class W extends WeakSet { add(v){ return super.add(v) } }; var o={}; var s=new W([o]); s.has(o)",
                "true",
            ),
            (
                "class M extends Map { set(){ throw 'setter throws' } }; var closed=false; var it={ [Symbol.iterator](){ return { next(){ return {value:['k','v'],done:false}; }, return(){ closed=true; return {}; } }; } }; var out='none'; try { new M(it); } catch(e) { out=String(e); } [out, closed].join()",
                "setter throws,true",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); var proto=Object.create(Map.prototype); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return proto;}}); var it={ get [Symbol.iterator](){ log.push('iter'); return function(){ return { next: function(){ return {done:true}; } }; }; } }; Reflect.construct(Map,[it],nt); log.join()",
                "proto,iter",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return 5;}}); var m=Reflect.construct(Map,[],nt); Object.getPrototypeOf(m)===Map.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(WeakRef,[{}],nt))===Array.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(FinalizationRegistry,[function(){}],nt))===Array.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(DisposableStack,[],nt))===Array.prototype",
                "true",
            ),
            (
                "var nt=(function(){}).bind(null); var calls=0; Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); var out; try{Reflect.construct(DisposableStack,[],nt); out='no';}catch(e){out=e.message;} [out,calls].join()",
                "boom,1",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Error.prototype;}}); Reflect.construct(Error,[{toString:function(){log.push('msg'); return 'm';}},{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,msg,cause",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return SuppressedError.prototype;}}); Reflect.construct(SuppressedError,[{},{},{toString:function(){log.push('msg'); return 'm';}},{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,msg",
            ),
            (
                "var order=0; function ao(n){ if(order!==n) throw new Error('order '+order+' expected '+n); order++; } var proxy=new Proxy(Error,{get:function(t,k){ if(k==='prototype'){ ao(0); return Error.prototype;} return t[k]; }}); new proxy({toString:function(){ao(1); return 'Argument';}}); order",
                "2",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return AggregateError.prototype;}}); Reflect.construct(AggregateError,[[],[],{get cause(){log.push('cause'); return 1;}}],nt); log.join()",
                "proto,cause",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return ArrayBuffer.prototype;}}); var opts={get maxByteLength(){log.push('max'); return undefined;}}; try{Reflect.construct(ArrayBuffer,[4294967297,opts],nt)}catch(e){log.push(e.name)}; log.join()",
                "max,proto,RangeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
