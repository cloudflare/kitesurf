// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the answer of a trap must not contradict. Few targets have a property that restricts any
//! answer, so each check first rules that out with a single lookup.

use alloc::format;
use alloc::vec::Vec;

use super::super::describe::value_text;
use super::super::object::define_data;
use super::super::reflect::{
    bool_value, desc_is_accessor, desc_is_generic, object_get, object_get_own_descriptor,
    object_is_extensible,
};
use super::array_like::{MAX_ITEMS, copy_elements};
use super::{key_text, key_to_atom, quoted_value, same_value, type_error};
use crate::atom::Atom;
use crate::builtins::array::length_of;
use crate::builtins::{Host, R, err, sval, with_roots};
use crate::error::{ErrorKind, error_parts};
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::Vm;
use crate::vm::plain_object::allows_any_answer;

/// Reads the property of `target` if it is one that cannot be changed. The caller needs `used`
/// afterwards, and by then nothing else may keep it alive.
fn fixed_property(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    atom: Atom,
    used: Value,
) -> R<Option<PropDesc>> {
    let found = with_roots(vm, |vm| {
        vm.root_temp(used);
        object_get_own_descriptor(vm, host, target, atom)
    })?;
    Ok(found.filter(|desc| !desc.configurable.unwrap_or(false)))
}

/// Checks a get or set trap answer against a property that cannot be changed.
fn check_fixed(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    atom: Atom,
    value: Value,
    set: bool,
) -> R<()> {
    if allows_any_answer(vm, target, atom)
        || (atom == Atom::LENGTH && crate::vm::plain_object::is_writable_dense_array(vm, target))
    {
        return Ok(());
    }
    let Some(desc) = fixed_property(vm, host, target, atom, value)? else {
        return Ok(());
    };
    let accessor = desc_is_accessor(&desc);
    let expected = desc.value.unwrap_or(Value::UNDEFINED);
    let violated = if accessor {
        if set {
            desc.set.unwrap_or(Value::UNDEFINED).is_undefined()
        } else {
            desc.get.unwrap_or(Value::UNDEFINED).is_undefined() && !value.is_undefined()
        }
    } else {
        !desc.writable.unwrap_or(true) && !same_value(vm, value, expected)
    };
    if !violated {
        return Ok(());
    }
    let name = key_text(vm, atom);
    if set {
        let kind = if accessor {
            "accessor property without a setter"
        } else {
            "data property with a different value"
        };
        return Err(type_error(&format!(
            "'set' on proxy: trap returned truish for property {name} which exists in the proxy target as a non-configurable and non-writable {kind}"
        )));
    }
    let got = quoted_value(vm, value);
    let message = if accessor {
        format!(
            "'get' on proxy: property {name} is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined' (got {got})"
        )
    } else {
        format!(
            "'get' on proxy: property {name} is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected {} but got {got})",
            quoted_value(vm, expected)
        )
    };
    Err(type_error(&message))
}

/// A property that cannot be changed has to keep its value.
/// One that has no getter either is always undefined.
pub(crate) fn get(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, result: Value) -> R<()> {
    check_fixed(vm, host, target, atom, result, false)
}

/// Checks a trap that reports success. It must not claim to have changed a property that
/// cannot be changed.
pub(crate) fn set(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, value: Value) -> R<()> {
    check_fixed(vm, host, target, atom, value, true)
}

/// A trap must not hide a property that cannot be deleted, nor one of an object that cannot get
/// any more. It may claim to have a property that the target lacks.
pub(crate) fn has(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, present: bool) -> R<()> {
    if present {
        return Ok(());
    }
    let id = target.as_object();
    let grows = id.is_some_and(|id| vm.heap.header(id).is_extensible());
    if grows && allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let Some(desc) = object_get_own_descriptor(vm, host, target, atom)? else {
        return Ok(());
    };
    let reason = if !desc.configurable.unwrap_or(false) {
        "which exists in the proxy target as non-configurable"
    } else if !object_is_extensible(vm, host, target)? {
        "but the proxy target is not extensible"
    } else {
        return Ok(());
    };
    Err(type_error(&format!(
        "'has' on proxy: trap returned falsish for property {} {reason}",
        key_text(vm, atom)
    )))
}

/// Checks a truish `deleteProperty` trap result against non-configurable and non-extensible
/// targets, skipping the descriptor lookup when the target is extensible and configurable.
pub(crate) fn delete(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom) -> R<()> {
    let grows = target
        .as_object()
        .is_some_and(|id| vm.heap.header(id).is_extensible());
    if grows && allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let Some(target_desc) = object_get_own_descriptor(vm, host, target, atom)? else {
        return Ok(());
    };
    let key_name = key_text(vm, atom);
    if !target_desc.configurable.unwrap_or(false) {
        return Err(error_parts(
            ErrorKind::TypeError,
            &[
                "'deleteProperty' on proxy: trap returned truish for property ",
                key_name.as_str(),
                " which is non-configurable in the proxy target",
            ],
        ));
    }
    if !object_is_extensible(vm, host, target)? {
        return Err(error_parts(
            ErrorKind::TypeError,
            &[
                "'deleteProperty' on proxy: trap returned truish for property ",
                key_name.as_str(),
                " but the proxy target is non-extensible",
            ],
        ));
    }
    Ok(())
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

pub(crate) fn from_property_descriptor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    desc: &PropDesc,
) -> R<Value> {
    with_roots(vm, |vm| {
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let id = super::fresh_ordinary(vm);
        let object = Value::from_object(id);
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
                let atom = vm.atoms.intern(name);
                define_data(vm, id, atom, value, PropertyFlags::DEFAULT)?;
            }
        }
        Ok(object)
    })
}

fn array_like_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u32> {
    let length = length_of(vm, host, value)?;
    if length > MAX_ITEMS as u64 {
        return Err(err(ErrorKind::RangeError, "array-like is too large"));
    }
    Ok(length as u32)
}

fn require_key(vm: &Vm, item: Value) -> R<()> {
    if item.is_string() || item.is_symbol() {
        return Ok(());
    }
    let text = value_text(vm, item);
    Err(error_parts(
        ErrorKind::TypeError,
        &[text.as_str(), " is not a valid property name"],
    ))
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
    if let Some(list) = copy_elements(vm, value) {
        if keys_only {
            for &item in &list {
                require_key(vm, item)?;
            }
        }
        return Ok(list);
    }
    let count = array_like_length(vm, host, value)?;
    let mut list: Vec<Value> = Vec::with_capacity(count as usize);
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let mut buf = [0u8; 10];
        for index in 0..count {
            vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
            let key = sval(vm, crate::atom::format_u32(index, &mut buf));
            let atom = key_to_atom(vm, host, key)?;
            let item = object_get(vm, host, value, atom, value)?;
            if keys_only {
                require_key(vm, item)?;
            }
            vm.root_temp(item);
            list.push(item);
        }
        Ok(())
    })?;
    Ok(list)
}
