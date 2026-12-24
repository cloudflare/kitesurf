// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `FormData` implementation and prototype installer.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable};

use crate::state::{install_ctor, install_method, make_js_array, make_proto, type_error};

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, get_hidden, install_symbol_method,
    make_iterator, new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj,
    value_to_string,
};

// FormData

pub(super) fn form_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, Value)>, JsError> {
    let array = get_hidden(vm, host, obj, "__ks_entries")?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let pair = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let name_val = get_element(vm, host, pair, Value::from_i32(0))?;
        let value = get_element(vm, host, pair, Value::from_i32(1))?;
        let name = value_to_string(vm, host, name_val)?;
        out.push((name, value));
    }
    Ok(out)
}

pub(super) fn form_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[(String, Value)],
) -> Result<(), JsError> {
    let mut pairs = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let name_val = str_value(vm, name);
        let pair = make_js_array(vm, host, &[name_val, *value], None);
        pairs.push(pair);
    }
    let array = make_js_array(vm, host, &pairs, None);
    set_hidden(vm, host, obj, "__ks_entries", array)
}

pub(super) fn form_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if value.is_object() {
        return Ok(value);
    }
    let text = value_to_string(vm, host, value)?;
    Ok(str_value(vm, &text))
}

pub(super) fn formdata_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "FormData")?;
    let obj = new_object_with_proto(vm, proto);
    let array = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_entries", array);
    Ok(Value::from_object(obj))
}

pub(super) fn formdata_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, arg(args, 1))?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.push((name, value));
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, arg(args, 1))?;
    let entries = form_entries(vm, host, obj)?;
    let mut out = Vec::with_capacity(entries.len() + 1);
    let mut inserted = false;
    for (k, v) in entries {
        if k == name {
            if !inserted {
                out.push((name.clone(), value));
                inserted = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !inserted {
        out.push((name, value));
    }
    form_store(vm, host, obj, &out)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.retain(|(k, _)| *k != name);
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        if k == name {
            return Ok(v);
        }
    }
    Ok(Value::NULL)
}

pub(super) fn formdata_get_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    let items: Vec<Value> = entries
        .into_iter()
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn formdata_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    Ok(bool_val(entries.iter().any(|(k, _)| *k == name)))
}

pub(super) fn formdata_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        vm.call_value(callback, this_arg, &[v, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let entries = form_entries(vm, host, obj)?;
    let mut items = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        match kind {
            0 => items.push(key_val),
            1 => items.push(v),
            _ => {
                let pair = make_js_array(vm, host, &[key_val, v], None);
                items.push(pair);
            }
        }
    }
    make_iterator(vm, host, items)
}

pub(super) fn formdata_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 0)
}

pub(super) fn formdata_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 1)
}

pub(super) fn formdata_entries_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 2)
}

pub(super) fn install_form_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "FormData", proto, formdata_ctor);
    install_method(vm, host, proto, "append", formdata_append);
    install_method(vm, host, proto, "set", formdata_set);
    install_method(vm, host, proto, "delete", formdata_delete);
    install_method(vm, host, proto, "get", formdata_get);
    install_method(vm, host, proto, "getAll", formdata_get_all);
    install_method(vm, host, proto, "has", formdata_has);
    install_method(vm, host, proto, "forEach", formdata_for_each);
    install_method(vm, host, proto, "keys", formdata_keys);
    install_method(vm, host, proto, "values", formdata_values);
    install_method(vm, host, proto, "entries", formdata_entries_iter);
    install_symbol_method(vm, host, proto, "iterator", formdata_entries_iter);
}
