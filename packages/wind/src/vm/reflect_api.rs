// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Public VM reflection helpers for host bridges (define, delete, has, keys, extensibility).

use crate::builtins::object::{Desc, KeyKind, define_own, key_kind, property_key_atom};
use crate::builtins::reflect::{
    object_delete, object_has, object_is_extensible, object_own_keys, object_prevent_extensions,
};
use crate::error::{ErrorKind, JsError};
use crate::host::{HostHooks, PropDesc};
use crate::value::Value;

use super::Vm;

pub(super) fn super_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    receiver: Value,
    atom: crate::atom::Atom,
) -> Result<Value, JsError> {
    let Some(target) = super::upvalue::super_base(vm).as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "super base is not an object",
        ));
    };
    super::property::get_super_property(vm, host, target, receiver, atom)
}

pub(super) fn super_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key_slot: usize,
    receiver: Value,
    value: Option<Value>,
) -> Result<Value, JsError> {
    use crate::builtins::reflect::{atom_key, object_get, object_set};

    if !target.is_object() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "super base is not an object",
        ));
    }
    let key = vm.regs[key_slot];
    let atom = property_key_atom(vm, host, key)?;
    let Some(value) = value else {
        // A compound assignment must reuse the converted key after the RHS runs.
        // The compiler reserves a temporary even for a local key expression.
        if key.is_object() {
            vm.regs[key_slot] = atom_key(vm, atom);
        }
        return object_get(vm, host, target, atom, receiver);
    };
    let written = object_set(vm, host, target, atom, value, receiver)?;
    let strict = vm
        .frames
        .last()
        .is_some_and(|f| f.has_flag(super::frame::FRAME_IS_STRICT));
    if !written && strict {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "cannot set super property",
        ));
    }
    Ok(value)
}

/// Defines or updates an own property on `target` using ordinary/exotic JS semantics.
pub fn define_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    desc: &PropDesc,
) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "target is not an object",
        ));
    };
    let kind: KeyKind = key_kind(vm, host, key)?;
    let internal = Desc {
        value: desc.value,
        writable: desc.writable,
        get: desc.get,
        set: desc.set,
        enumerable: desc.enumerable,
        configurable: desc.configurable,
    };
    define_own(vm, host, id, kind, &internal)
}

pub(super) fn define_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    attributes: u8,
) -> Result<(), JsError> {
    use crate::compiler::bytecode::DEFINE_SETTER;
    use crate::shape::PropertyFlags;

    let flags = PropertyFlags(attributes);
    let enumerable = flags.contains(PropertyFlags::ENUMERABLE);
    let configurable = flags.contains(PropertyFlags::CONFIGURABLE);
    let desc = if flags.is_accessor() {
        let setter = attributes & DEFINE_SETTER != 0;
        PropDesc {
            get: (!setter).then_some(value),
            set: setter.then_some(value),
            value: None,
            writable: None,
            enumerable: Some(enumerable),
            configurable: Some(configurable),
        }
    } else {
        PropDesc::data(value, flags.is_writable(), enumerable, configurable)
    };
    if !define_own_property(vm, host, target, key, &desc)? {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Cannot define property on object",
        ));
    }
    Ok(())
}

/// Deletes an own property (string, index, or symbol) from `target`.
pub fn delete_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    let atom = property_key_atom(vm, host, key)?;
    object_delete(vm, host, target, atom)
}

/// Returns whether `target` or its prototype chain has property `key` (string, index, or symbol).
pub fn has_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    let atom = property_key_atom(vm, host, key)?;
    object_has(vm, host, target, atom)
}

/// Returns all own property keys (indices, strings, and symbols) of `target`.
pub fn own_property_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<Vec<Value>, JsError> {
    object_own_keys(vm, host, target)
}

/// Returns whether `target` is extensible.
pub fn is_extensible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<bool, JsError> {
    object_is_extensible(vm, host, target)
}

/// Prevents further extensions on `target`.
pub fn prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<bool, JsError> {
    object_prevent_extensions(vm, host, target)
}

pub(super) fn nullish_error(recv: Value, property: &str, set: bool) -> JsError {
    let (verb, act) = [("read", "reading"), ("set", "setting")][usize::from(set)];
    let name = if recv.is_null() { "null" } else { "undefined" };
    JsError::new(
        ErrorKind::TypeError,
        format!("cannot {verb} properties of {name} ({act} '{property}')"),
    )
}

#[cold]
#[inline(never)]
pub(super) fn refuse_nullish(
    vm: &Vm,
    recv: Value,
    atom: crate::atom::Atom,
) -> Result<Value, JsError> {
    let property = vm.atoms.resolve(atom).unwrap_or("<symbol>");
    Err(nullish_error(recv, property, false))
}

pub(super) fn nullish_key_label(vm: &Vm, key: Value) -> String {
    if let Some(id) = key.as_string() {
        vm.heap.strings.to_rust_string_lossy(id)
    } else if let Some(n) = key.as_i32() {
        n.to_string()
    } else if key.is_symbol() {
        "<symbol>".to_owned()
    } else {
        String::new()
    }
}

pub(super) fn is_array_length_writable(vm: &mut Vm, header: crate::heap::ObjHeader) -> bool {
    if header.flags & crate::heap::FLAG_FROZEN != 0 {
        return false;
    }
    if header.shape != crate::value::ShapeId::DICT {
        return true;
    }
    let atom = vm.atoms.intern("length");
    !vm.heap
        .dicts
        .get_raw(header.aux)
        .and_then(|d| d.get(atom))
        .is_some_and(|e| !e.flags.is_writable())
}
