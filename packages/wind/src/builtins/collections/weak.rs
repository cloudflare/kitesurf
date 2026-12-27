// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared collection helpers plus `WeakMap`, `WeakSet`, `WeakRef`, and `FinalizationRegistry`.

use crate::atom::Atom;
use super::iterable_fast::{
    array_fast_path_ok, capture_array_iterator_originals, for_each_array, for_each_string,
    string_fast_path_ok,
};
pub(super) use crate::builtins::proxy::is_callable_value;
use crate::builtins::meta::{MethodSpec, install_method_one, install_methods};
use crate::builtins::{FALSE, R, TRUE, arg, ctor, err, to_bool, with_roots};
use crate::error::{ErrorKind, JsError, error_parts};
use crate::heap::{
    FinalizationRegistration, FinalizationRegistryData, FLAG_IS_PROTO, ObjHeader, ObjectKind,
    SlabClass, WeakMapData, WeakRefData, WeakSetData,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, NativeFnPtr, Vm, get_element, get_property};

pub(crate) type Host<'a> = &'a mut dyn HostHooks<Vm>;

pub(super) const SYMBOL_ITERATOR: SymbolId = SymbolId(0);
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
// These mark an object as an iterator whose state no script can reach. The tags of boxed
// primitives start with the same bytes, and other objects have none.
pub(crate) const MAP_KEYS: u32 = 0x4b53_6301;
pub(crate) const MAP_VALUES: u32 = 0x4b53_6302;
pub(crate) const MAP_ENTRIES: u32 = 0x4b53_6303;
pub(crate) const SET_VALUES: u32 = 0x4b53_6304;
pub(crate) const SET_ENTRIES: u32 = 0x4b53_6305;

pub(super) fn bool_value(flag: bool) -> Value {
    if flag { TRUE } else { FALSE }
}

pub(super) fn create_shaped_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    header.flags |= FLAG_IS_PROTO;
    vm.rooted_alloc_object(SlabClass::Class3, header)
}

pub(super) fn set_proto_entry(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
) {
    let _ = crate::vm::property::add_property(vm, id, atom, flags, value);
}

#[optimize(size)]
pub(super) fn this_object_payload(
    vm: &Vm,
    this: Value,
    kind: ObjectKind,
    method: &'static str,
) -> R<(ObjectId, u32)> {
    this.as_object()
        .filter(|&id| vm.heap.kind_of(id) == kind)
        .map(|id| (id, vm.heap.header(id).payload as u32))
        .ok_or_else(|| {
            let receiver = crate::builtins::describe::value_text(vm, this);
            error_parts(
                ErrorKind::TypeError,
                &[
                    "Method ",
                    method,
                    " called on incompatible receiver ",
                    receiver.as_str(),
                ],
            )
        })
}

pub(super) fn this_payload(vm: &Vm, this: Value, kind: ObjectKind, method: &'static str) -> R<u32> {
    this_object_payload(vm, this, kind, method).map(|(_, p)| p)
}

#[optimize(size)]
pub(super) fn require_new(vm: &Vm, this: Value, name: &str) -> R<()> {
    let ok = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if ok {
        return Ok(());
    }
    Err(error_parts(
        ErrorKind::TypeError,
        &["Constructor ", name, " requires 'new'"],
    ))
}

#[optimize(size)]
pub(super) fn global_proto(vm: &mut Vm, host: Host<'_>, name: &str) -> R<ObjectId> {
    let atom = vm.atoms.intern(name);
    let ctor = vm
        .global_binding(atom)
        .map(|binding| binding.value)
        .ok_or_else(|| err(ErrorKind::TypeError, "constructor missing"))?;
    let proto_atom = Atom::PROTOTYPE;
    let proto = get_property(vm, host, ctor, proto_atom)?;
    proto
        .as_object()
        .ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))
}

#[optimize(size)]
pub(super) fn ctor_proto(vm: &mut Vm, host: Host<'_>, this: Value, name: &str) -> R<ObjectId> {
    if let Some(id) = this.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::NativeFn
            && header.shape != ShapeId::PROXY
            && let Some(entry) = crate::builtins::object::own_entry(vm, id, Atom::PROTOTYPE)
            && !entry.flags.is_accessor()
            && let Some(proto) = entry.value.as_object()
        {
            return Ok(proto);
        }
    }
    let proto_atom = Atom::PROTOTYPE;
    if let Some(id) = get_property(vm, host, this, proto_atom)?.as_object() {
        return Ok(id);
    }
    let intrinsic = match name {
        "Map" => vm.intrinsics.map_proto,
        "Set" => vm.intrinsics.set_proto,
        _ => None,
    };
    match intrinsic {
        Some(proto) => Ok(proto),
        None => global_proto(vm, host, name),
    }
}

fn iterator_method(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    get_property(vm, host, value, Atom::from_symbol(SYMBOL_ITERATOR))
}

#[optimize(size)]
pub(super) fn close_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value) -> R<()> {
    if iterator.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    let ret = get_property(vm, host, iterator, Atom::RETURN)?;
    if ret.is_undefined() || ret.is_null() {
        return Ok(());
    }
    if !is_callable_value(vm, ret) {
        return Err(err(ErrorKind::TypeError, "iterator return is not callable"));
    }
    let result = vm.call_value(ret, iterator, &[], host)?;
    if result.as_object().is_none() {
        return Err(err(
            ErrorKind::TypeError,
            "iterator return result is not object",
        ));
    }
    Ok(())
}

#[optimize(size)]
fn close_on_error(vm: &mut Vm, host: Host<'_>, iterator: Value, error: JsError) -> JsError {
    let thrown = vm.take_thrown_value(&error);
    let base = vm.enter_roots();
    if let Some(value) = thrown {
        vm.root_temp(value);
    }
    let _ = close_iterator(vm, host, iterator);
    vm.clear_pending_thrown();
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
    vm.exit_roots(base);
    error
}

pub(super) fn iterator_next(vm: &mut Vm, host: Host<'_>, iterator: Value) -> R<Value> {
    let next = get_property(vm, host, iterator, Atom::NEXT)?;
    if !is_callable_value(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    Ok(next)
}

#[optimize(size)]
pub(super) fn iterator_step_value(
    vm: &mut Vm,
    host: Host<'_>,
    iterator: Value,
    next: Value,
) -> R<Option<Value>> {
    if let Some(item) = crate::vm::advance_builtin(vm, host, iterator, next)? {
        return Ok(item);
    }
    let result = vm.call_value(next, iterator, &[], host)?;
    if result.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "iterator result is not object"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(result);
        let done = crate::vm::step_property(vm, host, result, Atom::DONE)?;
        if to_bool(vm, done) {
            return Ok(None);
        }
        Ok(Some(crate::vm::step_property(
            vm,
            host,
            result,
            Atom::VALUE,
        )?))
    })
}
pub(super) type Sink<'a, 'b> = dyn FnMut(&mut Vm, Host<'_>, Value) -> R<()> + 'a;

#[optimize(size)]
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
        let text = crate::builtins::describe::call_site_text(vm, iterable);
        return Err(error_parts(
            ErrorKind::TypeError,
            &[
                text.as_str(),
                " is not iterable (cannot read property Symbol(Symbol.iterator))",
            ],
        ));
    }
    let iterator = vm.call_value(iter_fn, iterable, &[], host)?;
    if iterator.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    let base = vm.enter_roots();
    vm.root_temp(iterator);
    let outcome = (|| -> R<()> {
        let next = iterator_next(vm, host, iterator)?;
        vm.root_temp(next);
        loop {
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            let Some(value) = iterator_step_value(vm, host, iterator, next)? else {
                return Ok(());
            };
            let item_base = vm.enter_roots();
            vm.root_temp(value);
            let step = f(vm, host, value);
            vm.exit_roots(item_base);
            if let Err(error) = step {
                return Err(close_on_error(vm, host, iterator, error));
            }
        }
    })();
    vm.exit_roots(base);
    outcome
}

#[derive(Clone, Copy)]
pub(super) enum CollectionKind {
    WeakMap,
    WeakSet,
}

impl CollectionKind {
    fn spec(self) -> (&'static str, &'static str) {
        match self {
            Self::WeakMap => ("WeakMap", "set"),
            Self::WeakSet => ("WeakSet", "add"),
        }
    }

    fn entries(self) -> bool {
        matches!(self, Self::WeakMap)
    }

    fn alloc(self, vm: &mut Vm, proto: ObjectId) -> Value {
        match self {
            Self::WeakMap => alloc_weak_map(vm, proto),
            Self::WeakSet => alloc_weak_set(vm, proto),
        }
    }
}

/// Builds a collection from the iterable in args[0] through the target's adder method.
#[optimize(size)]
pub(super) fn construct_collection(
    vm: &mut Vm,
    host: Host<'_>,
    kind: CollectionKind,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let (name, adder_name) = kind.spec();
    require_new(vm, this, name)?;
    let proto = ctor_proto(vm, host, this, name)?;
    let base = vm.enter_roots();
    let target = kind.alloc(vm, proto);
    vm.root_temp(target);
    let outcome = (|| -> R<()> {
        let iterable = arg(args, 0);
        if iterable.is_undefined() || iterable.is_null() {
            return Ok(());
        }
        let adder_atom = vm.atoms.intern(adder_name);
        let adder = get_property(vm, host, target, adder_atom)?;
        if !is_callable_value(vm, adder) {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[name, " ", adder_name, " method is not callable"],
            ));
        }
        vm.root_temp(adder);
        if kind.entries() {
            for_each_iterable(vm, host, iterable, |vm, host, item| {
                if item.as_object().is_none() {
                    let text = crate::builtins::describe::value_text(vm, item);
                    return Err(error_parts(
                        ErrorKind::TypeError,
                        &["Iterator value ", text.as_str(), " is not an entry object"],
                    ));
                }
                let inner = vm.enter_roots();
                let step = (|| -> R<()> {
                    let key = get_element(vm, host, item, Value::from_i32(0))?;
                    vm.root_temp(key);
                    let value = get_element(vm, host, item, Value::from_i32(1))?;
                    vm.root_temp(value);
                    vm.call_value(adder, target, &[key, value], host)?;
                    Ok(())
                })();
                vm.exit_roots(inner);
                step
            })
        } else {
            for_each_iterable(vm, host, iterable, |vm, host, item| {
                vm.call_value(adder, target, &[item], host)?;
                Ok(())
            })
        }
    })();
    vm.exit_roots(base);
    outcome.map(|()| target)
}

#[optimize(size)]
pub(super) fn can_be_held_weakly(vm: &Vm, value: Value) -> bool {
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

pub(super) fn weak_map_key_error() -> crate::error::JsError {
    err(ErrorKind::TypeError, "Invalid value used as weak map key")
}

pub(crate) fn weak_map_store(vm: &mut Vm, payload: u32, key: Value, value: Value) {
    if let Some(mut data) = vm.heap.weak_maps.get_raw_mut(payload) {
        data.entries.insert(key, value);
        data.last_key = key;
        data.last_value = value;
    }
}

pub(super) fn weak_map_get_value(vm: &Vm, payload: u32, key: Value) -> Option<Value> {
    let data = vm.heap.weak_maps.get_raw(payload)?;
    if data.last_key.to_bits() == key.to_bits() {
        return Some(data.last_value);
    }
    data.entries.get(&key).copied()
}

#[inline(always)]
#[optimize(size)]
pub(crate) fn weak_map_shortcut(vm: &mut Vm, this: Value, key: Value, has_only: bool) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, map) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakMap || key.as_object().is_none() {
        return Value::EMPTY;
    }
    let Some(data) = vm.heap.weak_maps.get_raw(map) else {
        return Value::EMPTY;
    };
    if data.last_key.to_bits() == key.to_bits() {
        return if has_only { TRUE } else { data.last_value };
    }
    weak_map_shortcut_miss(vm, map, key, has_only)
}

#[inline(never)]
#[optimize(size)]
fn weak_map_shortcut_miss(vm: &mut Vm, map: u32, key: Value, has_only: bool) -> Value {
    let found = vm
        .heap
        .weak_maps
        .get_raw(map)
        .and_then(|data| data.entries.get(&key).copied());
    let Some(value) = found else {
        return if has_only { FALSE } else { Value::UNDEFINED };
    };
    vm.heap.weak_maps.revise(map, |data| {
        data.last_key = key;
        data.last_value = value;
    });
    if has_only { TRUE } else { value }
}

/// Checks `WeakSet.prototype.has` for object keys without entering `call_native_slow`.
/// Non-WeakSet receivers and non-object keys return `Value::EMPTY` for the full built-in.
#[inline(never)]
#[optimize(size)]
pub(crate) fn weak_set_shortcut(vm: &Vm, this: Value, key: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, set) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakSet || key.as_object().is_none() {
        return Value::EMPTY;
    }
    let found = vm
        .heap
        .weak_sets
        .get_raw(set)
        .is_some_and(|data| data.entries.contains(&key));
    bool_value(found)
}

/// Adds an object key to a `WeakSet` without entering `call_native_slow`.
/// Non-WeakSet receivers and non-object keys return `Value::EMPTY` for the full built-in.
#[inline(never)]
#[optimize(size)]
pub(crate) fn weak_set_add_shortcut(vm: &mut Vm, this: Value, key: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let (kind, set) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakSet || key.as_object().is_none() {
        return Value::EMPTY;
    }
    let inserted = vm.heap.weak_sets.mutate_bytes(set, |data| {
        let before_cap = data.entries.capacity();
        if !data.entries.insert(key) {
            return (false, None);
        }
        let after_cap = data.entries.capacity();
        let delta = (after_cap != before_cap).then(|| {
            let stride = core::mem::size_of::<Value>() + 1;
            (before_cap * stride, after_cap * stride)
        });
        (true, delta)
    });
    if inserted == Some(true) {
        vm.heap.weak_sets.note_write(set);
    }
    this
}

/// Allocates a collection object whose state lives in an arena at `raw`.
#[optimize(size)]
pub(super) fn alloc_payload_object(
    vm: &mut Vm,
    kind: ObjectKind,
    proto: ObjectId,
    raw: u32,
) -> Value {
    let mut header = ObjHeader::new(kind);
    header.proto = Some(proto);
    header.payload = u64::from(raw);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

fn alloc_weak_map(vm: &mut Vm, proto: ObjectId) -> Value {
    let raw = vm.heap.weak_maps.alloc_raw(WeakMapData::default());
    alloc_payload_object(vm, ObjectKind::WeakMap, proto, raw)
}

fn alloc_weak_set(vm: &mut Vm, proto: ObjectId) -> Value {
    let raw = vm.heap.weak_sets.alloc_raw(WeakSetData::default());
    alloc_payload_object(vm, ObjectKind::WeakSet, proto, raw)
}

fn weak_map_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    construct_collection(vm, host, CollectionKind::WeakMap, this, args)
}

fn weak_map_get(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.get")?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Ok(Value::UNDEFINED);
    }
    Ok(weak_map_get_value(vm, payload, key).unwrap_or(Value::UNDEFINED))
}

fn weak_map_set(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.set")?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Err(weak_map_key_error());
    }
    weak_map_store(vm, payload, key, arg(args, 1));
    Ok(this)
}

fn weak_map_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.has")?;
    let key = arg(args, 0);
    let found = can_be_held_weakly(vm, key) && weak_map_get_value(vm, payload, key).is_some();
    Ok(bool_value(found))
}

#[optimize(size)]
fn weak_map_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakMap, "WeakMap.prototype.delete")?;
    let key = arg(args, 0);
    if !can_be_held_weakly(vm, key) {
        return Ok(FALSE);
    }
    let data = vm.heap.weak_maps.get_raw_mut(payload);
    let removed = data.and_then(|mut data| {
        if data.last_key.to_bits() == key.to_bits() {
            data.last_key = Value::EMPTY;
            data.last_value = Value::EMPTY;
        }
        data.entries.remove(&key)
    });
    Ok(bool_value(removed.is_some()))
}

fn weak_set_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    construct_collection(vm, host, CollectionKind::WeakSet, this, args)
}

#[optimize(size)]
fn weak_set_add(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakSet, "WeakSet.prototype.add")?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Err(err(ErrorKind::TypeError, "Invalid value used in weak set"));
    }
    if let Some(mut data) = vm.heap.weak_sets.get_raw_mut(payload) {
        data.entries.insert(value);
    }
    Ok(this)
}

#[optimize(size)]
fn weak_set_has(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakSet, "WeakSet.prototype.has")?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Ok(FALSE);
    }
    let data = vm.heap.weak_sets.get_raw(payload);
    Ok(bool_value(
        data.is_some_and(|data| data.entries.contains(&value)),
    ))
}

#[optimize(size)]
fn weak_set_delete(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakSet, "WeakSet.prototype.delete")?;
    let value = arg(args, 0);
    if !can_be_held_weakly(vm, value) {
        return Ok(FALSE);
    }
    let data = vm.heap.weak_sets.get_raw_mut(payload);
    Ok(bool_value(
        data.is_some_and(|mut data| data.entries.remove(&value)),
    ))
}

#[optimize(size)]
fn weak_ref_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    require_new(vm, this, "WeakRef")?;
    let target = arg(args, 0);
    if !can_be_held_weakly(vm, target) {
        return Err(err(ErrorKind::TypeError, "WeakRef: invalid target"));
    }
    let proto = ctor_proto(vm, host, this, "WeakRef")?;
    vm.keep_for_job(target);
    let raw = vm.heap.weak_refs.alloc_raw(WeakRefData {
        target: Some(target),
    });
    Ok(alloc_payload_object(vm, ObjectKind::WeakRef, proto, raw))
}

#[optimize(size)]
fn weak_ref_deref(vm: &mut Vm, _h: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let payload = this_payload(vm, this, ObjectKind::WeakRef, "WeakRef.prototype.deref")?;
    let Some(value) = vm.heap.weak_refs.get_raw(payload).and_then(|d| d.target) else {
        return Ok(Value::UNDEFINED);
    };
    vm.keep_for_job(value);
    Ok(value)
}

#[optimize(size)]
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
    let value = alloc_payload_object(vm, ObjectKind::FinalizationRegistry, proto, payload_raw);
    vm.exit_roots(base);
    Ok(value)
}

#[optimize(size)]
fn finalization_register(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::FinalizationRegistry,
        "FinalizationRegistry.prototype.register",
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

#[optimize(size)]
fn finalization_unregister(vm: &mut Vm, _h: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::FinalizationRegistry,
        "FinalizationRegistry.prototype.unregister",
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

const WEAK_CTORS: [(&str, NativeFnPtr); 4] = [
    ("WeakMap", weak_map_ctor),
    ("WeakSet", weak_set_ctor),
    ("WeakRef", weak_ref_ctor),
    ("FinalizationRegistry", finalization_registry_ctor),
];
#[rustfmt::skip]
const WEAK_MAP_METHODS: [MethodSpec; 4] = [
    MethodSpec::direct("get", weak_map_get),
    MethodSpec::direct("set", weak_map_set),
    MethodSpec::direct("has", weak_map_has),
    MethodSpec::direct("delete", weak_map_delete),
];
#[rustfmt::skip]
const WEAK_SET_METHODS: [MethodSpec; 3] = [
    MethodSpec::direct("add", weak_set_add),
    MethodSpec::direct("has", weak_set_has),
    MethodSpec::direct("delete", weak_set_delete),
];
#[rustfmt::skip]
const WEAK_REF_METHODS: [MethodSpec; 1] = [MethodSpec::direct("deref", weak_ref_deref)];
#[rustfmt::skip]
const FINALIZATION_METHODS: [MethodSpec; 2] = [
    MethodSpec::direct("register", finalization_register),
    MethodSpec::direct("unregister", finalization_unregister),
];

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
pub(super) fn install(vm: &mut Vm, host: Host<'_>) {
    capture_array_iterator_originals(vm, host);
    let object_proto = vm.intrinsics.object_proto;
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    for (index, &(name, ctor_fn)) in WEAK_CTORS.iter().enumerate() {
        let proto = create_shaped_proto(vm, object_proto);
        if index == 0 {
            vm.intrinsics.weak_map_proto = Some(proto);
        } else if index == 1 {
            vm.intrinsics.weak_set_proto = Some(proto);
        }
        vm.root_temp(Value::from_object(proto));
        let ctor_value = ctor(vm, host, name, ctor_fn, Some(proto));
        vm.root_temp(ctor_value);
        if let Some(id) = ctor_value.as_object() {
            let _ = crate::builtins::object::define_data(
                vm,
                id,
                Atom::PROTOTYPE,
                Value::from_object(proto),
                PropertyFlags::NONE,
            );
        }
        if index >= 2 {
            let tag = crate::builtins::sval(vm, name);
            let _ = crate::builtins::object::define_data(
                vm,
                proto,
                tag_atom,
                tag,
                PropertyFlags::CONFIGURABLE,
            );
        }
        let methods: &[MethodSpec] = match index {
            0 => &WEAK_MAP_METHODS,
            1 => &WEAK_SET_METHODS,
            2 => &WEAK_REF_METHODS,
            _ => &FINALIZATION_METHODS,
        };
        install_methods(vm, host, Value::from_object(proto), methods);
        set_proto_entry(vm, proto, Atom::CONSTRUCTOR, METHOD_FLAGS, ctor_value);
        if index == 3 && vm.proposals {
            let spec = MethodSpec::direct("cleanupSome", super::finalization::cleanup_some);
            let _ = install_method_one(vm, host, Value::from_object(proto), spec);
        }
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
            #[cfg(feature = "local-disposable")]
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return Array.prototype;}}); Object.getPrototypeOf(Reflect.construct(DisposableStack,[],nt))===Array.prototype",
                "true",
            ),
            #[cfg(feature = "local-disposable")]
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
