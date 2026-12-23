// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property descriptor and array-like conversions used by `Proxy` and `Reflect`.

use super::array_like::{MAX_ITEMS, copy_elements};
use super::{fresh_ordinary, index_to_key, is_callable_value, key_to_atom, type_error};
use crate::atom::Atom;
use crate::builtins::describe::value_text;
use crate::builtins::object::define_data;
use crate::builtins::reflect::{bool_value, desc_is_accessor, desc_is_data, object_get, object_has};
use crate::builtins::{R, err, to_num, with_roots};
use crate::error::ErrorKind;
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::Vm;

const DF: &str = "enumerable,configurable,value,writable,get,set";

/// The caller has a root frame open, because a later field can run page code.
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
        vm.root_temp(item);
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
    _host: &mut dyn HostHooks<Vm>,
    desc: &PropDesc,
) -> R<Value> {
    with_roots(vm, |vm| {
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let id = fresh_ordinary(vm);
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
    let length_atom = Atom::LENGTH;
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
