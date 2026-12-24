// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Reflect` builtins and shared object internal-method helpers.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_own_property_desc, set_property};

use super::meta::{self, MethodSpec};
use super::proxy;
use super::proxy::{
    call_function, construct_function, create_list_from_array_like, from_property_descriptor,
    is_callable_value, is_constructor_value, to_property_descriptor,
};
pub use super::object::property_key_atom as key_to_atom;
use super::{R, arg, fresh_object, make_array_owned, sval, with_roots};

#[path = "reflect_ta.rs"]
mod reflect_ta;
pub(crate) use reflect_ta::own_index_count;
pub(crate) fn define_typed_numeric(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    reflect_ta::define_own(vm, host, id, atom, desc)
}
#[path = "reflect_methods.rs"]
mod methods;
use methods::*;

fn type_error(message: &str) -> JsError {
    super::err(ErrorKind::TypeError, message)
}
pub(crate) use super::object::b as bool_value;
pub(crate) fn desc_is_accessor(desc: &PropDesc) -> bool {
    desc.get.is_some() || desc.set.is_some()
}
pub(crate) fn desc_is_data(desc: &PropDesc) -> bool {
    desc.value.is_some() || desc.writable.is_some()
}
pub(crate) fn desc_is_generic(desc: &PropDesc) -> bool {
    !desc_is_accessor(desc) && !desc_is_data(desc)
}
pub(crate) fn complete_descriptor(mut desc: PropDesc) -> PropDesc {
    if desc_is_accessor(&desc) {
        desc.get.get_or_insert(Value::UNDEFINED);
        desc.set.get_or_insert(Value::UNDEFINED);
    } else {
        desc.value.get_or_insert(Value::UNDEFINED);
        desc.writable.get_or_insert(false);
    }
    desc.enumerable.get_or_insert(false);
    desc.configurable.get_or_insert(false);
    desc
}
fn require_object(value: Value, method: &str) -> R<Value> {
    if value.is_object() {
        return Ok(value);
    }
    Err(type_error(&format!("{method} called on non-object")))
}
fn keyed_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    method: &str,
) -> R<(Value, Atom)> {
    let target = require_object(arg(args, 0), method)?;
    let atom = key_to_atom(vm, host, arg(args, 1))?;
    Ok((target, atom))
}
fn object_id(value: Value) -> R<ObjectId> {
    value
        .as_object()
        .ok_or_else(|| type_error("target is not an object"))
}
pub(crate) use crate::vm::atom_key_value as atom_key;
pub(crate) fn is_proxy(vm: &Vm, id: ObjectId) -> bool {
    crate::vm::property_cold::is_proxy_object(vm.heap.header(id))
}
pub(crate) use crate::vm::property_cold::ensure_dict;
pub(crate) fn ordinary_own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return with_roots(vm, |vm| {
            vm.root_temp(Value::from_object(id));
            vm.root_atom(atom);
            let key = atom_key(vm, atom);
            vm.root_temp(key);
            get_own_property_desc(vm, host, Value::from_object(id), key)
        });
    }
    crate::vm::property_cold::own_descriptor_atom(vm, host, id, atom)
}
pub(crate) fn object_get_own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<Option<PropDesc>> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_get_own_property_descriptor(vm, host, id, atom);
    }
    ordinary_own_descriptor(vm, host, id, atom)
}
/// The getter and setter of a plain object's own accessor property. Accessors live in the
/// dictionary, so this reads one without building a descriptor. Returns `None` when the target
/// is not plain, the name is private, or the property is not an accessor.
fn plain_accessor(vm: &Vm, id: ObjectId, atom: Atom) -> Option<(Value, Value)> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || crate::vm::is_private_atom(atom)
        || (header.elements.is_some() && crate::vm::property_cold::atom_index(vm, atom).is_some())
    {
        return None;
    }
    let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
    entry
        .flags
        .is_accessor()
        .then_some((entry.value, entry.setter))
}
pub fn object_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    receiver: Value,
) -> R<Value> {
    let id = object_id(target)?;
    if let Some(found) = crate::vm::plain_object::read_cached(vm, id, atom) {
        return Ok(found);
    }
    if let Some((getter, setter)) = plain_accessor(vm, id, atom) {
        if let Some(value) =
            super::function_legacy::restricted_get(vm, host, receiver, atom, getter, setter)?
        {
            return Ok(value);
        }
        if !is_callable_value(vm, getter) {
            return Ok(Value::UNDEFINED);
        }
        return vm.call_value(getter, receiver, &[], host);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(receiver);
        vm.root_atom(atom);
        crate::vm::property_cold::get_on_chain(vm, host, id, receiver, atom, false)
    })
}
pub(crate) fn object_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<bool> {
    let id = object_id(target)?;
    if let Some(found) = crate::vm::plain_object::has_cached(vm, id, atom) {
        return Ok(found);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_atom(atom);
        crate::vm::property_cold::has_property_full(vm, host, target, atom)
    })
}
#[optimize(size)]
pub(crate) fn object_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<bool> {
    let id = object_id(target)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_atom(atom);
        let result = crate::vm::property_cold::delete_property_raw(vm, host, target, atom)?;
        if result && vm.global_object == Some(id) {
            crate::vm::sync_global_definition(vm, id, atom);
        }
        Ok(result)
    })
}
fn ordinary_define_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    let object_desc = super::object::Desc::from(*desc);
    let key = match crate::vm::property_cold::atom_index(vm, atom) {
        Some(index) => super::object::KeyKind::Index(index),
        None => super::object::KeyKind::Atom(atom),
    };
    super::object::define_own(vm, host, id, key, &object_desc)
}
pub(crate) fn object_define_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_define_own_property(vm, host, id, atom, desc);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_atom(atom);
        if vm.heap.kind_of(id) == ObjectKind::Host {
            let key = super::object::key_value(vm, super::object::KeyKind::Atom(atom));
            vm.root_temp(key);
            return host.host_define_own_prop(vm, vm.heap.header(id).host_handle(), key, *desc);
        }
        if reflect_ta::is_typed_numeric_key(vm, id, atom) {
            return define_typed_numeric(vm, host, id, atom, desc);
        }
        let defined = ordinary_define_own(vm, host, id, atom, desc)?;
        if defined {
            crate::vm::sync_global_definition(vm, id, atom);
        }
        Ok(defined)
    })
}
fn call_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    desc: &PropDesc,
    receiver: Value,
    value: Value,
) -> R<bool> {
    let setter = desc.set.unwrap_or(Value::UNDEFINED);
    if !is_callable_value(vm, setter) {
        return Ok(false);
    }
    call_function(vm, host, setter, receiver, &[value])?;
    Ok(true)
}
pub fn object_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_set(vm, host, id, atom, value, receiver);
    }
    if let Some((_, setter)) = plain_accessor(vm, id, atom) {
        if !is_callable_value(vm, setter) {
            return Ok(false);
        }
        vm.call_value(setter, receiver, &[value], host)?;
        return Ok(true);
    }
    // An index belongs with the elements, where a definition puts it.
    // Everything else ends up where an assignment to the target would put it.
    let own = receiver.as_object() == Some(id);
    if (own
        || (proxy::defines_on(vm, receiver, id)
            && crate::vm::property_cold::atom_index(vm, atom).is_none()))
        && crate::vm::plain_object::assign(vm, id, atom, value)
    {
        return Ok(true);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(value);
        vm.root_temp(receiver);
        vm.root_atom(atom);
        if own {
            return set_property(vm, host, target, atom, value, false);
        }
        let mut writable = true;
        let mut current = Some(id);
        while let Some(obj) = current {
            if is_proxy(vm, obj) {
                return proxy::proxy_set(vm, host, obj, atom, value, receiver);
            }
            let host_handle = match vm.heap.header(obj).kind {
                ObjectKind::Host => Some(vm.heap.header(obj).host_handle()),
                _ => None,
            };
            if host_handle.is_none() && reflect_ta::is_typed_numeric_key(vm, obj, atom) {
                if receiver.as_object() == Some(obj) {
                    return set_property(vm, host, Value::from_object(obj), atom, value, false);
                }
                if !crate::vm::has_property(vm, host, Value::from_object(obj), atom)? {
                    return Ok(true);
                }
            }
            let Some(desc) = ordinary_own_descriptor(vm, host, obj, atom)? else {
                current = match host_handle {
                    Some(handle) => host.host_get_proto(vm, handle)?,
                    None => vm.heap.header(obj).proto,
                };
                continue;
            };
            if desc_is_accessor(&desc) {
                return call_setter(vm, host, &desc, receiver, value);
            }
            writable = desc.writable.unwrap_or(false);
            break;
        }
        if !writable || !receiver.is_object() {
            return Ok(false);
        }
        let existing = object_get_own_descriptor(vm, host, receiver, atom)?;
        match existing {
            None => object_define_own(
                vm,
                host,
                receiver,
                atom,
                &PropDesc::data(value, true, true, true),
            ),
            Some(desc) if desc_is_accessor(&desc) || !desc.writable.unwrap_or(false) => Ok(false),
            Some(_) => object_define_own(
                vm,
                host,
                receiver,
                atom,
                &PropDesc {
                    value: Some(value),
                    ..PropDesc::default()
                },
            ),
        }
    })
}
pub(crate) fn object_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<Vec<Value>> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_own_keys(vm, host, id);
    }
    crate::vm::materialize_closure_meta(vm, id);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_own_keys(vm, header.host_handle());
    }
    crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
    let mut keys = Vec::new();
    crate::builtins::object::own_keys_into(vm, id, false, true, &mut keys)?;
    Ok(keys)
}
#[optimize(size)]
pub fn object_get_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<Option<ObjectId>> {
    let id = object_id(target)?;
    super::object::get_proto(vm, host, id)
}
#[optimize(size)]
pub fn object_set_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    proto: Option<ObjectId>,
) -> R<bool> {
    let id = object_id(target)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        if let Some(proto) = proto {
            vm.root_temp(Value::from_object(proto));
        }
        super::object::set_proto(vm, host, id, proto)
    })
}
#[optimize(size)]
pub(crate) fn object_is_extensible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_is_extensible(vm, host, id);
    }
    let header = vm.heap.header(id);
    Ok(header.flags & FLAG_EXTENSIBLE != 0
        && (header.kind != ObjectKind::Host
            || host.host_is_extensible(vm, header.host_handle())?))
}
#[optimize(size)]
pub(crate) fn object_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_prevent_extensions(vm, host, id);
    }
    if vm.heap.header(id).kind == ObjectKind::TypedArray
        && super::object::typed_array_prevent_extensions_blocked(vm, id)
    {
        return Ok(false);
    }
    let mut header = vm.heap.header(id);
    header.flags &= !FLAG_EXTENSIBLE;
    vm.heap.set_header(id, &header);
    Ok(true)
}
const METHODS: &[MethodSpec] = &[
    MethodSpec::magic("apply", reflect_method, 1),
    MethodSpec::direct("construct", reflect_construct),
    MethodSpec::magic("defineProperty", reflect_method, 3),
    MethodSpec::magic("deleteProperty", reflect_method, 4),
    MethodSpec::magic("get", reflect_method, 5),
    MethodSpec::magic("getOwnPropertyDescriptor", reflect_method, 6),
    MethodSpec::magic("getPrototypeOf", reflect_method, 7),
    MethodSpec::magic("has", reflect_method, 8),
    MethodSpec::magic("isExtensible", reflect_method, 9),
    MethodSpec::magic("ownKeys", reflect_method, 10),
    MethodSpec::magic("preventExtensions", reflect_method, 11),
    MethodSpec::magic("set", reflect_method, 12),
    MethodSpec::magic("setPrototypeOf", reflect_method, 13),
];
/// Installs the global `Reflect` object and its thirteen methods.
#[optimize(size)]
pub fn install_reflect_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_roots();
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let reflect = Value::from_object(id);
    vm.root_temp(reflect);
    meta::install_methods(vm, host, reflect, METHODS);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "Reflect");
    vm.root_temp(tag);
    let _ = super::object::define_data(vm, id, tag_atom, tag, PropertyFlags::CONFIGURABLE);
    super::object::install_stdlib_tags(vm, host);
    let atom = vm.atoms.intern("Reflect");
    vm.declare_global(atom, reflect, true);
    vm.exit_roots(base);
}
