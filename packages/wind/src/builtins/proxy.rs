// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Proxy` exotic object: traps, invariants, and `Proxy.revocable`.
use crate::atom::Atom;
use crate::compiler::bytecode::ChunkFlags;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader, ProxyData, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call_text::not_constructible;
use crate::vm::plain_object::allows_any_answer;
use crate::vm::{Vm, ops, unwrap_proxy};
use super::reflect::{
    atom_key, bool_value, complete_descriptor, desc_is_accessor, desc_is_data, desc_is_generic,
    ensure_dict, object_define_own, object_delete, object_get, object_get_own_descriptor,
    object_get_proto, object_has, object_is_extensible, object_own_keys, object_prevent_extensions,
    object_set, object_set_proto,
};
use super::describe::value_text;
use super::{
    FLAG_NON_CONSTRUCTIBLE, R, arg, ctor, err, fresh_object, make_array_owned, method, set_prop,
    sval, to_bool, to_num, with_roots,
};
mod array_like;
use array_like::MAX_ITEMS;
pub(crate) use array_like::copy_elements;
const DF: &str = "enumerable,configurable,value,writable,get,set";
const CTOR_FLAGS: u16 = FLAG_CTOR | FLAG_NON_CONSTRUCTIBLE;
fn type_error(message: &str) -> JsError {
    err(ErrorKind::TypeError, message)
}
fn key_text(vm: &Vm, atom: Atom) -> String {
    let text = match atom.symbol_id() {
        Some(symbol) => value_text(vm, Value::from_symbol(symbol)),
        None => vm.atoms.resolve(atom).unwrap_or("").to_owned(),
    };
    format!("'{text}'")
}
fn quoted_value(vm: &Vm, value: Value) -> String {
    format!("'{}'", value_text(vm, value))
}
pub(crate) fn same_value(vm: &Vm, left: Value, right: Value) -> bool {
    if left.is_number() && right.is_number() {
        let a = left.as_f64().unwrap_or(f64::NAN);
        let b = right.as_f64().unwrap_or(f64::NAN);
        return a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan());
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return vm.heap.strings.code_units(a) == vm.heap.strings.code_units(b);
    }
    if let (Some(a), Some(b)) = (left.as_bigint(), right.as_bigint()) {
        return vm.heap.bigint(a) == vm.heap.bigint(b);
    }
    left.to_bits() == right.to_bits()
}
pub(crate) fn key_to_atom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<Atom> {
    ops::value_to_atom(vm, host, key)
}
pub(crate) fn index_to_key(vm: &mut Vm, index: u32) -> Value {
    sval(vm, &index.to_string())
}
fn closure_constructible(vm: &Vm, header: ObjHeader) -> bool {
    let body = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
        .and_then(|chunk| vm.chunks.get(chunk))
        .and_then(|entry| entry.as_resident());
    let non_ctor =
        ChunkFlags::ARROW | ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::METHOD;
    header.flags & FLAG_NON_CONSTRUCTIBLE == 0 && body.is_some_and(|b| b.flags.0 & non_ctor == 0)
}
fn callable_target(vm: &Vm, value: Value, construct: bool) -> bool {
    let Some(header) = unwrap_proxy(vm, value) else {
        return false;
    };
    match header.kind {
        ObjectKind::Closure => !construct || closure_constructible(vm, header),
        ObjectKind::NativeFn => !construct || header.flags & CTOR_FLAGS == FLAG_CTOR,
        ObjectKind::Host => {
            let callable = header.flags & FLAG_CALLABLE != 0;
            callable && (!construct || header.flags & FLAG_CTOR != 0)
        }
        _ => !construct && header.flags & FLAG_CALLABLE != 0,
    }
}
pub(crate) fn is_callable_value(vm: &Vm, value: Value) -> bool {
    callable_target(vm, value, false)
}
pub(crate) fn is_constructor_value(vm: &Vm, value: Value) -> bool {
    callable_target(vm, value, true)
}
pub(crate) fn call_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
) -> R<Value> {
    call_function_weighted(vm, host, callee, this, args, 1)
}
fn call_function_weighted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
    weight: u32,
) -> R<Value> {
    if let Some(id) = callee.as_object()
        && super::reflect::is_proxy(vm, id)
    {
        return proxy_apply(vm, host, id, this, args);
    }
    vm.call_value_weighted(callee, this, args, host, weight)
}
fn call_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    trap: Value,
    handler: Value,
    args: &[Value],
) -> R<Value> {
    call_function_weighted(vm, host, trap, handler, args, 2)
}
pub(crate) fn construct_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    args: &[Value],
    new_target: Value,
) -> R<Value> {
    vm.construct_value_with_target(host, target, args, new_target)
}
fn same_optional(vm: &Vm, incoming: Option<Value>, current: Value) -> bool {
    incoming.is_none_or(|value| same_value(vm, value, current))
}
pub(crate) fn is_compatible_descriptor(
    vm: &Vm,
    extensible: bool,
    desc: &PropDesc,
    current: Option<&PropDesc>,
) -> bool {
    if desc_is_generic(desc) && desc.enumerable.is_none() && desc.configurable.is_none() {
        return true;
    }
    let Some(current) = current else {
        return extensible;
    };
    let configurable = current.configurable.unwrap_or(false);
    if !configurable {
        let changed_config = desc.configurable == Some(true);
        let changed_enum = desc
            .enumerable
            .is_some_and(|enumerable| current.enumerable != Some(enumerable));
        if changed_config || changed_enum {
            return false;
        }
    }
    if desc_is_generic(desc) || configurable {
        return true;
    }
    if desc_is_accessor(current) != desc_is_accessor(desc) {
        return false;
    }
    if desc_is_accessor(desc) {
        let get_ok = same_optional(vm, desc.get, current.get.unwrap_or(Value::UNDEFINED));
        let set_ok = same_optional(vm, desc.set, current.set.unwrap_or(Value::UNDEFINED));
        return get_ok && set_ok;
    }
    if !current.writable.unwrap_or(false) {
        if desc.writable == Some(true) {
            return false;
        }
        return same_optional(vm, desc.value, current.value.unwrap_or(Value::UNDEFINED));
    }
    true
}
pub(crate) fn merge_descriptor(current: &PropDesc, desc: &PropDesc) -> PropDesc {
    let mut merged = *current;
    merged.enumerable = desc.enumerable.or(merged.enumerable);
    merged.configurable = desc.configurable.or(merged.configurable);
    if desc_is_generic(desc) {
        return merged;
    }
    let incoming_accessor = desc_is_accessor(desc);
    if incoming_accessor != desc_is_accessor(current) {
        let convert = if incoming_accessor {
            PropDesc {
                value: None,
                writable: None,
                get: Some(desc.get.unwrap_or(Value::UNDEFINED)),
                set: Some(desc.set.unwrap_or(Value::UNDEFINED)),
                ..merged
            }
        } else {
            PropDesc {
                value: Some(desc.value.unwrap_or(Value::UNDEFINED)),
                writable: Some(desc.writable.unwrap_or(false)),
                get: None,
                set: None,
                ..merged
            }
        };
        return convert;
    }
    if incoming_accessor {
        merged.get = desc.get.or(merged.get);
        merged.set = desc.set.or(merged.set);
    } else {
        merged.value = desc.value.or(merged.value);
        merged.writable = desc.writable.or(merged.writable);
    }
    merged
}
fn fresh_ordinary(vm: &mut Vm) -> ObjectId {
    fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    )
}
pub(crate) fn to_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<PropDesc> {
    if !value.is_object() {
        return Err(type_error("property description must be an object"));
    }
    let mut desc = PropDesc::default();
    for name in DF.split(',') {
        let atom = vm.atoms.intern(name);
        if !object_has(vm, host, value, atom)? {
            continue;
        }
        let item = object_get(vm, host, value, atom, value)?;
        match name {
            "enumerable" => desc.enumerable = Some(crate::vm::ops::to_boolean(vm, item)),
            "configurable" => desc.configurable = Some(crate::vm::ops::to_boolean(vm, item)),
            "value" => desc.value = Some(item),
            "writable" => desc.writable = Some(crate::vm::ops::to_boolean(vm, item)),
            "get" | "set" => {
                if !item.is_undefined() && !is_callable_value(vm, item) {
                    return Err(type_error("accessor must be callable"));
                }
                if name == "get" {
                    desc.get = Some(item);
                } else {
                    desc.set = Some(item);
                }
            }
            _ => {}
        }
    }
    if desc_is_accessor(&desc) && desc_is_data(&desc) {
        return Err(type_error("invalid descriptor with mixed fields"));
    }
    Ok(desc)
}
pub(crate) fn from_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    desc: &PropDesc,
) -> R<Value> {
    with_roots(vm, |vm| {
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let object = Value::from_object(fresh_ordinary(vm));
        vm.root_temp(object);
        for (name, value) in [
            ("value", desc.value),
            ("writable", desc.writable.map(bool_value)),
            ("get", desc.get),
            ("set", desc.set),
            ("enumerable", desc.enumerable.map(bool_value)),
            ("configurable", desc.configurable.map(bool_value)),
        ] {
            if let Some(value) = value {
                set_prop(vm, host, object, name, value);
            }
        }
        Ok(object)
    })
}
pub(crate) fn create_list_from_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    keys_only: bool,
) -> R<Vec<Value>> {
    if !value.is_object() {
        return Err(type_error("CreateListFromArrayLike called on non-object"));
    }
    let is_key = |item: &Value| item.is_string() || item.is_symbol();
    if let Some(list) = copy_elements::<Vec<Value>>(vm, value) {
        if keys_only && let Some(&item) = list.iter().find(|item| !is_key(item)) {
            return Err(type_error(&format!(
                "{} is not a valid property name",
                value_text(vm, item)
            )));
        }
        return Ok(list);
    }
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let length_atom = vm.atoms.intern("length");
    let length_value = object_get(vm, host, value, length_atom, value)?;
    let number = to_num(vm, host, length_value)?;
    let length = if number.is_nan() {
        0.0
    } else {
        number.max(0.0).trunc().min(MAX_SAFE)
    };
    if length > MAX_ITEMS as f64 {
        return Err(err(ErrorKind::RangeError, "array-like is too large"));
    }
    let count = length as u32;
    let mut list: Vec<Value> = Vec::with_capacity(count as usize);
    with_roots(vm, |vm| {
        vm.root_temp(value);
        for index in 0..count {
            let key = index_to_key(vm, index);
            let atom = key_to_atom(vm, host, key)?;
            let item = object_get(vm, host, value, atom, value)?;
            if keys_only && !is_key(&item) {
                return Err(type_error(&format!(
                    "{} is not a valid property name",
                    value_text(vm, item)
                )));
            }
            vm.root_temp(item);
            list.push(item);
        }
        Ok(())
    })?;
    Ok(list)
}
fn active_proxy(vm: &Vm, id: ObjectId) -> R<ProxyData> {
    let header = vm.heap.header(id);
    let Some(data) = vm.heap.proxies.get_raw(header.payload as u32).copied() else {
        return Err(type_error("invalid proxy object"));
    };
    if data.revoked || !data.target.is_object() || !data.handler.is_object() {
        return Err(type_error("Cannot perform operation on a revoked proxy"));
    }
    Ok(data)
}
fn get_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
    name: &str,
) -> R<Option<Value>> {
    let atom = vm.atoms.intern(name);
    let value = object_get(vm, host, handler, atom, handler)?;
    if value.is_nullish() {
        return Ok(None);
    }
    if !is_callable_value(vm, value) {
        return Err(type_error(&format!(
            "proxy handler trap {name} is not a function"
        )));
    }
    Ok(Some(value))
}
fn target_has_call(vm: &Vm, target: Value) -> bool {
    match target.as_object() {
        Some(id) if vm.heap.kind_of(id) == ObjectKind::Proxy => {
            vm.heap.header(id).flags & FLAG_CALLABLE != 0
        }
        _ => is_callable_value(vm, target),
    }
}
fn create_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    handler: Value,
) -> R<Value> {
    let _ = host;
    if !target.is_object() || !handler.is_object() {
        return Err(type_error(
            "Cannot create proxy with a non-object as target or handler",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(handler);
        let data = ProxyData {
            target,
            handler,
            revoked: false,
        };
        let raw = vm.heap.proxies.alloc_raw(data);
        let mut header = ObjHeader::new(ObjectKind::Proxy);
        if target_has_call(vm, target) {
            header.flags |= FLAG_CALLABLE;
        }
        header.shape = ShapeId::PROXY;
        header.payload = u64::from(raw);
        let id = vm.rooted_alloc_object(SlabClass::Class0, header);
        Ok(Value::from_object(id))
    })
}
fn revoke_proxy_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = arg(args, 0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let header = vm.heap.header(id);
    if let Some(mut data) = vm.heap.proxies.get_raw_mut(header.payload as u32) {
        data.revoked = true;
        data.target = Value::NULL;
        data.handler = Value::NULL;
    }
    Ok(Value::UNDEFINED)
}
fn reset_fn_meta(vm: &mut Vm, value: Value, name: &str, length: u32, non_ctor: bool) -> R<()> {
    let Some(id) = value.as_object() else {
        return Ok(());
    };
    let raw = ensure_dict(vm, id)?;
    let name_atom = vm.atoms.intern("name");
    let length_atom = vm.atoms.intern("length");
    let proto_atom = vm.atoms.intern("prototype");
    let name_value = sval(vm, name);
    {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else {
            return Ok(());
        };
        dict.remove(name_atom);
        dict.remove(length_atom);
        dict.remove(proto_atom);
        let flags = PropertyFlags::CONFIGURABLE;
        let length_value = Value::from_i32(length as i32);
        dict.insert(length_atom, flags, length_value, Value::UNDEFINED);
        dict.insert(name_atom, flags, name_value, Value::UNDEFINED);
    }
    if non_ctor {
        let mut header = vm.heap.header(id);
        header.flags |= FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
    }
    Ok(())
}
fn proxy_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let proxy =
        super::object::get_global(vm, "Proxy").ok_or_else(|| type_error("uninitialized"))?;
    if this.to_bits() != proxy.to_bits() {
        if crate::vm::context_new_target(vm, this).is_none() {
            return Err(type_error("Proxy constructor requires 'new'"));
        }
        crate::vm::mark_new_target_prototype_read(vm, host, this);
    }
    create_proxy(vm, host, arg(args, 0), arg(args, 1))
}
fn proxy_revocable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let proxy = create_proxy(vm, host, arg(args, 0), arg(args, 1))?;
    with_roots(vm, |vm| {
        vm.root_temp(proxy);
        let factory = super::object::get_global(vm, "__ks_proxy_revoke_factory")
            .ok_or_else(|| type_error("uninitialized"))?;
        let native = super::object::get_global(vm, "__ks_proxy_revoke_native")
            .ok_or_else(|| type_error("uninitialized"))?;
        let revoke = call_function(vm, host, factory, Value::UNDEFINED, &[native, proxy])?;
        vm.root_temp(revoke);
        reset_fn_meta(vm, revoke, "", 0, true)?;
        let result = Value::from_object(fresh_ordinary(vm));
        vm.root_temp(result);
        set_prop(vm, host, result, "proxy", proxy);
        set_prop(vm, host, result, "revoke", revoke);
        Ok(result)
    })
}
/// Installs the global `Proxy` constructor and `Proxy.revocable`.
pub fn install_proxy_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_roots();
    let proxy = ctor(vm, host, "Proxy", proxy_ctor, None);
    let _ = reset_fn_meta(vm, proxy, "Proxy", 2, false);
    method(vm, host, proxy, "revocable", proxy_revocable);
    let revoke_name = vm.atoms.intern("revoke");
    let native = vm.register_native(revoke_name, revoke_proxy_native);
    let native_atom = vm.atoms.intern("__ks_proxy_revoke_native");
    vm.declare_global(native_atom, native, true);
    let factory_atom = vm.atoms.intern("__ks_proxy_revoke_factory");
    let source = "(function(fn, p) { return function() { \
        if (new.target !== undefined) throw new TypeError('revoke is not a constructor'); \
        fn(p); }; })";
    if let Ok(factory) = vm.eval_source(source, host) {
        vm.declare_global(factory_atom, factory, true);
    }
    vm.exit_roots(base);
}
/// Implements the `Proxy` `[[Apply]]` internal method and its trap.
pub fn proxy_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    this_value: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(this_value);
        for &value in args {
            vm.root_temp(value);
        }
        let data = active_proxy(vm, id)?;
        if !is_callable_value(vm, data.target) {
            return Err(type_error("proxy target is not callable"));
        }
        let Some(trap) = get_trap(vm, host, data.handler, "apply")? else {
            return call_function(vm, host, data.target, this_value, args);
        };
        vm.root_temp(trap);
        let arguments = make_array_owned(vm, args.to_vec())?;
        vm.root_temp(arguments);
        let trap_args = [data.target, this_value, arguments];
        call_trap(vm, host, trap, data.handler, &trap_args)
    })
}
/// Implements the `Proxy` `[[Construct]]` internal method and its trap.
pub fn proxy_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    args: &[Value],
    new_target: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(new_target);
        for &value in args {
            vm.root_temp(value);
        }
        let data = active_proxy(vm, id)?;
        if !is_constructor_value(vm, data.target) {
            return Err(not_constructible(vm, Value::from_object(id)));
        }
        let Some(trap) = get_trap(vm, host, data.handler, "construct")? else {
            return construct_function(vm, host, data.target, args, new_target);
        };
        vm.root_temp(trap);
        let arguments = make_array_owned(vm, args.to_vec())?;
        vm.root_temp(arguments);
        let trap_args = [data.target, arguments, new_target];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
        if !result.is_object() {
            return Err(type_error("proxy construct trap must return an object"));
        }
        Ok(result)
    })
}
/// Implements the `Proxy` `[[Get]]` internal method and its trap.
pub fn proxy_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    receiver: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(receiver);
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "get")? else {
            return object_get(vm, host, data.target, atom, receiver);
        };
        vm.root_temp(trap);
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let trap_args = [data.target, key, receiver];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
        if !allows_any_answer(vm, data.target, atom)
            && let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)?
            && !target_desc.configurable.unwrap_or(false)
        {
            let violated = if desc_is_accessor(&target_desc) {
                target_desc.get.unwrap_or(Value::UNDEFINED).is_undefined() && !result.is_undefined()
            } else {
                !target_desc.writable.unwrap_or(true)
                    && !same_value(vm, result, target_desc.value.unwrap_or(Value::UNDEFINED))
            };
            if violated {
                let key_name = key_text(vm, atom);
                let message = if desc_is_accessor(&target_desc) {
                    format!(
                        "'get' on proxy: property {key_name} is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined' (got {})",
                        quoted_value(vm, result)
                    )
                } else {
                    let expected = target_desc.value.unwrap_or(Value::UNDEFINED);
                    format!(
                        "'get' on proxy: property {key_name} is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected {} but got {})",
                        quoted_value(vm, expected),
                        quoted_value(vm, result)
                    )
                };
                return Err(type_error(&message));
            }
        }
        Ok(result)
    })
}
/// Implements the `Proxy` `[[Set]]` internal method and its trap.
pub fn proxy_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(value);
        vm.root_temp(receiver);
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "set")? else {
            return object_set(vm, host, data.target, atom, value, receiver);
        };
        vm.root_temp(trap);
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let trap_args = [data.target, key, value, receiver];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        if !allows_any_answer(vm, data.target, atom)
            && let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)?
            && !target_desc.configurable.unwrap_or(false)
        {
            let violated = if desc_is_accessor(&target_desc) {
                target_desc.set.unwrap_or(Value::UNDEFINED).is_undefined()
            } else {
                !target_desc.writable.unwrap_or(true)
                    && !same_value(vm, value, target_desc.value.unwrap_or(Value::UNDEFINED))
            };
            if violated {
                let key_name = key_text(vm, atom);
                let message = if desc_is_accessor(&target_desc) {
                    format!(
                        "'set' on proxy: trap returned truish for property {key_name} which exists in the proxy target as a non-configurable and non-writable accessor property without a setter"
                    )
                } else {
                    format!(
                        "'set' on proxy: trap returned truish for property {key_name} which exists in the proxy target as a non-configurable and non-writable data property with a different value"
                    )
                };
                return Err(type_error(&message));
            }
        }
        Ok(true)
    })
}
/// Implements the `Proxy` `[[HasProperty]]` internal method and its trap.
pub fn proxy_has(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, atom: Atom) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "has")? else {
            return object_has(vm, host, data.target, atom);
        };
        vm.root_temp(trap);
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let result = call_trap(vm, host, trap, data.handler, &[data.target, key])?;
        vm.root_temp(result);
        let present = to_bool(vm, result);
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        if !present {
            if let Some(target_desc) = target_desc {
                let key_name = key_text(vm, atom);
                if !target_desc.configurable.unwrap_or(false) {
                    return Err(type_error(&format!(
                        "'has' on proxy: trap returned falsish for property {key_name} which exists in the proxy target as non-configurable"
                    )));
                }
                if !object_is_extensible(vm, host, data.target)? {
                    return Err(type_error(&format!(
                        "'has' on proxy: trap returned falsish for property {key_name} but the proxy target is not extensible"
                    )));
                }
            }
            return Ok(false);
        }
        Ok(true)
    })
}
/// Implements the `Proxy` `[[Delete]]` internal method and its trap.
pub fn proxy_delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "deleteProperty")? else {
            return object_delete(vm, host, data.target, atom);
        };
        vm.root_temp(trap);
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let result = call_trap(vm, host, trap, data.handler, &[data.target, key])?;
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)? else {
            return Ok(true);
        };
        let key_name = key_text(vm, atom);
        if !target_desc.configurable.unwrap_or(false) {
            return Err(type_error(&format!(
                "'deleteProperty' on proxy: trap returned truish for property {key_name} which is non-configurable in the proxy target"
            )));
        }
        if !object_is_extensible(vm, host, data.target)? {
            return Err(type_error(&format!(
                "'deleteProperty' on proxy: trap returned truish for property {key_name} but the proxy target is non-extensible"
            )));
        }
        Ok(true)
    })
}
/// Implements the `Proxy` `[[GetPrototypeOf]]` internal method and its trap.
pub fn proxy_get_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> R<Option<ObjectId>> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "getPrototypeOf")? else {
            return object_get_proto(vm, host, data.target);
        };
        vm.root_temp(trap);
        let result = call_trap(vm, host, trap, data.handler, &[data.target])?;
        vm.root_temp(result);
        let trap_proto = if result.is_null() {
            None
        } else {
            Some(result.as_object().ok_or_else(|| {
                type_error("'getPrototypeOf' on proxy: trap returned neither object nor null")
            })?)
        };
        if object_is_extensible(vm, host, data.target)? {
            return Ok(trap_proto);
        }
        if trap_proto != object_get_proto(vm, host, data.target)? {
            return Err(type_error(
                "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype",
            ));
        }
        Ok(trap_proto)
    })
}
/// Implements the `Proxy` `[[SetPrototypeOf]]` internal method and its trap.
pub fn proxy_set_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "setPrototypeOf")? else {
            return object_set_proto(vm, host, data.target, proto);
        };
        vm.root_temp(trap);
        let proto_value = proto.map_or(Value::NULL, Value::from_object);
        let result = call_trap(vm, host, trap, data.handler, &[data.target, proto_value])?;
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        if object_is_extensible(vm, host, data.target)? {
            return Ok(true);
        }
        if proto != object_get_proto(vm, host, data.target)? {
            return Err(type_error(
                "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target",
            ));
        }
        Ok(true)
    })
}
/// Implements the `Proxy` `[[IsExtensible]]` internal method and its trap.
pub fn proxy_is_extensible(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "isExtensible")? else {
            return object_is_extensible(vm, host, data.target);
        };
        vm.root_temp(trap);
        let result = call_trap(vm, host, trap, data.handler, &[data.target])?;
        vm.root_temp(result);
        let trap_result = to_bool(vm, result);
        let target_extensible = object_is_extensible(vm, host, data.target)?;
        if trap_result != target_extensible {
            return Err(type_error(&format!(
                "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '{target_extensible}')"
            )));
        }
        Ok(trap_result)
    })
}
/// Implements the `Proxy` `[[PreventExtensions]]` internal method and its trap.
pub fn proxy_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "preventExtensions")? else {
            return object_prevent_extensions(vm, host, data.target);
        };
        vm.root_temp(trap);
        let result = call_trap(vm, host, trap, data.handler, &[data.target])?;
        vm.root_temp(result);
        let trap_result = to_bool(vm, result);
        if trap_result && object_is_extensible(vm, host, data.target)? {
            return Err(type_error(
                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
            ));
        }
        Ok(trap_result)
    })
}
/// Implements the `Proxy` `[[GetOwnProperty]]` internal method and its trap.
pub fn proxy_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "getOwnPropertyDescriptor")? else {
            return object_get_own_descriptor(vm, host, data.target, atom);
        };
        vm.root_temp(trap);
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let result = call_trap(vm, host, trap, data.handler, &[data.target, key])?;
        vm.root_temp(result);
        let key_name = key_text(vm, atom);
        let trap_desc = if result.is_undefined() {
            None
        } else if result.is_object() {
            Some(to_property_descriptor(vm, host, result)?)
        } else {
            return Err(type_error(&format!(
                "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined for property {key_name}"
            )));
        };
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        let extensible = object_is_extensible(vm, host, data.target)?;
        let Some(trap_desc) = trap_desc else {
            let Some(target_desc) = target_desc else {
                return Ok(None);
            };
            if !target_desc.configurable.unwrap_or(false) {
                return Err(type_error(&format!(
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property {key_name} which is non-configurable in the proxy target"
                )));
            }
            if !extensible {
                return Err(type_error(&format!(
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property {key_name} which exists in the non-extensible proxy target"
                )));
            }
            return Ok(None);
        };
        let full = complete_descriptor(trap_desc);
        if !is_compatible_descriptor(vm, extensible, &full, target_desc.as_ref()) {
            return Err(type_error(&format!(
                "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property {key_name} that is incompatible with the existing property in the proxy target"
            )));
        }
        let target_config = target_desc
            .as_ref()
            .map(|d| d.configurable.unwrap_or(false));
        if !full.configurable.unwrap_or(false) && target_config != Some(false) {
            return Err(type_error(&format!(
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property {key_name} which is either non-existent or configurable in the proxy target"
            )));
        }
        let drops_writable = !desc_is_accessor(&full) && full.writable == Some(false);
        let target_writable = target_desc
            .as_ref()
            .is_some_and(|d| !desc_is_accessor(d) && d.writable == Some(true));
        if drops_writable && target_writable && full.configurable != Some(true) {
            return Err(type_error(&format!(
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property {key_name} which is non-configurable, writable in the proxy target"
            )));
        }
        Ok(Some(full))
    })
}
/// Implements the `Proxy` `[[DefineOwnProperty]]` internal method and its trap.
pub fn proxy_define_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "defineProperty")? else {
            return object_define_own(vm, host, data.target, atom, desc);
        };
        vm.root_temp(trap);
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let desc_object = from_property_descriptor(vm, host, desc)?;
        vm.root_temp(desc_object);
        let trap_args = [data.target, key, desc_object];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        let extensible = object_is_extensible(vm, host, data.target)?;
        let setting_config_false = desc.configurable == Some(false);
        let key_name = key_text(vm, atom);
        let Some(target_desc) = target_desc else {
            if !extensible {
                return Err(type_error(&format!(
                    "'defineProperty' on proxy: trap returned truish for adding property {key_name}  to the non-extensible proxy target"
                )));
            }
            if setting_config_false {
                return Err(type_error(&format!(
                    "'defineProperty' on proxy: trap returned truish for defining non-configurable property {key_name} which is either non-existent or configurable in the proxy target"
                )));
            }
            return Ok(true);
        };
        if !is_compatible_descriptor(vm, extensible, desc, Some(&target_desc)) {
            return Err(type_error(&format!(
                "'defineProperty' on proxy: trap returned truish for adding property {key_name}  that is incompatible with the existing property in the proxy target"
            )));
        }
        let drops_writable = !desc_is_accessor(&target_desc)
            && target_desc.writable == Some(true)
            && desc.writable == Some(false);
        let target_configurable = target_desc.configurable.unwrap_or(false);
        if setting_config_false && target_configurable {
            return Err(type_error(&format!(
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property {key_name} which is either non-existent or configurable in the proxy target"
            )));
        }
        if !target_configurable && drops_writable {
            return Err(type_error(&format!(
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property {key_name} which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object."
            )));
        }
        Ok(true)
    })
}
fn key_position(vm: &Vm, keys: &[Value], target: Value) -> Option<usize> {
    keys.iter().position(|&key| same_value(vm, key, target))
}
/// Implements the `Proxy` `[[OwnPropertyKeys]]` internal method and its trap.
pub fn proxy_own_keys(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Vec<Value>> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let data = active_proxy(vm, id)?;
        let Some(trap) = get_trap(vm, host, data.handler, "ownKeys")? else {
            return object_own_keys(vm, host, data.target);
        };
        vm.root_temp(trap);
        let result = call_trap(vm, host, trap, data.handler, &[data.target])?;
        vm.root_temp(result);
        if !result.is_object() {
            return Err(type_error("CreateListFromArrayLike called on non-object"));
        }
        let trap_result = create_list_from_array_like(vm, host, result, true)?;
        for &key in &trap_result {
            vm.root_temp(key);
        }
        let duplicate = (0..trap_result.len()).any(|index| {
            let key = trap_result[index];
            trap_result[index + 1..]
                .iter()
                .any(|&other| same_value(vm, key, other))
        });
        if duplicate {
            return Err(type_error(
                "'ownKeys' on proxy: trap returned duplicate entries",
            ));
        }
        let extensible = object_is_extensible(vm, host, data.target)?;
        let target_keys = object_own_keys(vm, host, data.target)?;
        for &key in &target_keys {
            vm.root_temp(key);
        }
        let mut non_configurable: Vec<Value> = Vec::new();
        let mut configurable: Vec<Value> = Vec::new();
        for &key in &target_keys {
            let Ok(atom) = key_to_atom(vm, host, key) else {
                continue;
            };
            let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)? else {
                continue;
            };
            if target_desc.configurable.unwrap_or(false) {
                configurable.push(key);
            } else {
                non_configurable.push(key);
            }
        }
        if extensible && non_configurable.is_empty() {
            return Ok(trap_result);
        }
        let mut unchecked = trap_result.clone();
        for &key in &non_configurable {
            let Some(position) = key_position(vm, &unchecked, key) else {
                return Err(type_error(&format!(
                    "'ownKeys' on proxy: trap result did not include {}",
                    quoted_value(vm, key)
                )));
            };
            unchecked.remove(position);
        }
        if extensible {
            return Ok(trap_result);
        }
        for &key in &configurable {
            let Some(position) = key_position(vm, &unchecked, key) else {
                return Err(type_error(&format!(
                    "'ownKeys' on proxy: trap result did not include {}",
                    quoted_value(vm, key)
                )));
            };
            unchecked.remove(position);
        }
        if !unchecked.is_empty() {
            return Err(type_error(
                "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
            ));
        }
        Ok(trap_result)
    })
}

#[cfg(test)]
#[path = "proxied_callback_tests.rs"]
mod proxied_callback_tests;
#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
