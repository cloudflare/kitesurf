// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared collection prototypes, payload allocation, and iterator plumbing.

use crate::atom::Atom;
use super::iterable_fast::{array_fast_path_ok, for_each_array, for_each_string, string_fast_path_ok};
pub(super) use crate::builtins::proxy::is_callable_value;
use crate::builtins::{FALSE, R, TRUE, arg, err, to_bool, with_roots};
use crate::error::{ErrorKind, JsError, error_parts};
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass, WeakMapData, WeakSetData};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm, get_element, get_property};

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
