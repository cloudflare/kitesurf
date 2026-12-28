// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Network byte/string helpers plus the `Headers` implementation.

use wind::builtins::typed_array::view::{buffer_slice, view_parts, write_view_bytes};
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, get_property, is_callable, own_enumerable_keys};

use crate::binding_macros::IntoJs;
use crate::idl::BindingContext;
use crate::idl::types::HeadersIdl;
use crate::state::{make_js_array, make_proto, type_error, with_state_mut};
use crate::wind_interface;

use super::encoding::read_bytes_value;
use super::fetch::{is_forbidden_request_header, is_forbidden_request_header_name};
use super::helpers::{
    arg, arg_string, array_len, get_hidden, get_hidden_string, global_value, install_symbol_method,
    is_array_value, make_iterator, new_object_with_proto, proto_of_global, set_hidden, str_value,
    this_obj, to_bool, value_to_number, value_to_string,
};

pub(super) fn get_hidden_string_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<Vec<String>, JsError> {
    let array = get_hidden(vm, host, obj, key)?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = get_element(vm, host, array, Value::from_i32(i as i32))?;
        out.push(value_to_string(vm, host, item)?);
    }
    Ok(out)
}

pub(super) fn set_hidden_string_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    items: &[String],
) -> Result<(), JsError> {
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        values.push(str_value(vm, item));
    }
    let array = make_js_array(vm, host, &values, None);
    set_hidden(vm, host, obj, key, array)
}

// Stores a byte slice in a compact Uint8Array (one byte per element, no JS array).
pub(crate) fn bytes_to_uint8_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
) -> Value {
    let Ok(len) = u32::try_from(bytes.len()) else {
        return Value::UNDEFINED;
    };
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Value::UNDEFINED;
    }
    let Ok(array) = vm.construct_value_with_target(host, ctor, &[Value::from_u32(len)], ctor)
    else {
        return Value::UNDEFINED;
    };
    write_view_bytes(vm, array, 0, bytes);
    array
}

pub(super) fn js_array_to_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    value_to_bytes(vm, host, value)
}

pub(crate) fn value_to_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    let Some(id) = value.as_object() else {
        return Ok(Vec::new());
    };
    if let Some(bytes) = object_bytes(vm, id) {
        return Ok(bytes);
    }
    let len = array_len(vm, host, value);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
        let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
        out.push(n as u8);
    }
    Ok(out)
}

// Copies an ArrayBuffer or one-byte TypedArray view directly, avoiding per-element reads.
fn object_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    match vm.heap.kind_of(id) {
        ObjectKind::ArrayBuffer => buffer_slice(vm, id).map(|bytes| bytes.to_vec()),
        ObjectKind::TypedArray => typed_array_bytes(vm, id),
        _ => None,
    }
}

fn typed_array_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    let parts = view_parts(vm, id)?;
    let byte_len = match TypedArrayKind::from_code(parts.kind) {
        Some(kind) => (parts.length as usize).checked_mul(kind.elem_size() as usize)?,
        None if parts.kind == 0xFF => parts.length as usize,
        None => return None,
    };
    let start = parts.byte_offset as usize;
    let end = start.checked_add(byte_len)?;
    buffer_slice(vm, parts.buffer)?
        .get(start..end)
        .map(|b| b.to_vec())
}

pub(super) fn body_to_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    if let Some(sid) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(sid);
        return Ok(text.into_bytes());
    }
    if let Some(id) = value.as_object() {
        if let Ok(bytes) = get_hidden(vm, host, id, "__ks_blob_bytes")
            && bytes.is_object()
        {
            return value_to_bytes(vm, host, bytes);
        }
        if let Ok(params) = get_hidden_string(vm, host, id, "__ks_params")
            && let Some(text) = params
        {
            return Ok(text.into_bytes());
        }
    }
    if value.is_object() {
        let kind = vm.heap.kind_of(value.as_object().unwrap());
        if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
            return read_bytes_value(vm, host, value);
        }
    }
    let text = value_to_string(vm, host, value)?;
    Ok(text.into_bytes())
}

pub(super) fn headers_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let flat = get_hidden_string_array(vm, host, obj, "__ks_entries")?;
    let mut pairs = Vec::with_capacity(flat.len() / 2);
    let mut i = 0;
    while i + 1 < flat.len() {
        pairs.push((flat[i].clone(), flat[i + 1].clone()));
        i += 2;
    }
    Ok(pairs)
}

pub(super) fn headers_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    pairs: &[(String, String)],
) -> Result<(), JsError> {
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (k, v) in pairs {
        flat.push(k.clone());
        flat.push(v.clone());
    }
    set_hidden_string_array(vm, host, obj, "__ks_entries", &flat)
}

pub(super) fn new_headers_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pairs: &[(String, String)],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Headers")?;
    let obj = new_object_with_proto(vm, proto);
    headers_store(vm, host, obj, pairs)?;
    Ok(obj)
}

pub(super) fn headers_from_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
) -> Result<ObjectId, JsError> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if init.is_object() {
        if let Some(id) = init.as_object()
            && get_hidden(vm, host, id, "__ks_entries").is_ok_and(|v| v.is_object())
        {
            let existing = get_hidden_string_array(vm, host, id, "__ks_entries")?;
            let mut i = 0;
            while i + 1 < existing.len() {
                pairs.push((existing[i].clone(), existing[i + 1].clone()));
                i += 2;
            }
            return new_headers_object(vm, host, &pairs);
        }
        if is_array_value(vm, host, init) {
            let len = array_len(vm, host, init);
            for i in 0..len {
                let pair = get_element(vm, host, init, Value::from_i32(i as i32))?;
                let key_val = get_element(vm, host, pair, Value::from_i32(0))?;
                let value_val = get_element(vm, host, pair, Value::from_i32(1))?;
                let key = value_to_string(vm, host, key_val)?
                    .trim()
                    .to_ascii_lowercase();
                let value = value_to_string(vm, host, value_val)?;
                pairs.push((key, value));
            }
        } else if init.is_string() {
            let text = value_to_string(vm, host, init)?;
            for line in text.split(['\r', '\n']) {
                if line.is_empty() {
                    continue;
                }
                if let Some((k, v)) = line.split_once(':') {
                    pairs.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                }
            }
        } else {
            let keys = own_enumerable_keys(vm, host, init)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let value = get_property(vm, host, init, atom)?;
                let value_text = value_to_string(vm, host, value)?;
                pairs.push((key_text.trim().to_ascii_lowercase(), value_text));
            }
        }
    } else if !init.is_undefined() && !init.is_null() {
        let text = value_to_string(vm, host, init)?;
        for line in text.split(['\r', '\n']) {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                pairs.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
    }
    new_headers_object(vm, host, &pairs)
}

pub(super) fn headers_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = headers_from_init(vm, host, arg(args, 0))?;
    Ok(Value::from_object(obj))
}

struct HeadersBinding<'a> {
    ctx: BindingContext<'a>,
    this: Value,
}

impl<'a> HeadersBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>, this: Value) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
            this,
        }
    }
}

fn is_request_guarded(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> bool {
    get_hidden(vm, host, obj, "__ks_request_guard")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false)
}

fn set_header_entry(
    pairs: Vec<(String, String)>,
    name: &str,
    value: &str,
) -> Vec<(String, String)> {
    let mut inserted = false;
    let mut out = Vec::with_capacity(pairs.len() + 1);
    for (k, v) in pairs {
        if k == name {
            if !inserted {
                out.push((name.to_owned(), value.to_owned()));
                inserted = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !inserted {
        out.push((name.to_owned(), value.to_owned()));
    }
    out
}

#[allow(non_snake_case)]
impl HeadersIdl for HeadersBinding<'_> {
    fn append(&self, name: String, value: String) -> Result<(), JsError> {
        let name = name.trim().to_ascii_lowercase();
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header(&name, &value) {
                return Ok(());
            }
            let mut pairs = headers_entries(vm, host, obj)?;
            pairs.push((name, value));
            headers_store(vm, host, obj, &pairs)
        })
    }

    fn delete(&self, name: String) -> Result<(), JsError> {
        let name = name.trim().to_ascii_lowercase();
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header_name(&name) {
                return Ok(());
            }
            let mut pairs = headers_entries(vm, host, obj)?;
            pairs.retain(|(k, _)| *k != name);
            headers_store(vm, host, obj, &pairs)
        })
    }

    fn get(&self, name: String) -> Result<Option<String>, JsError> {
        let name = name.trim().to_ascii_lowercase();
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = headers_entries(vm, host, obj)?;
            let values: Vec<String> = pairs
                .into_iter()
                .filter(|(k, _)| *k == name)
                .map(|(_, v)| v)
                .collect();
            if values.is_empty() {
                Ok(None)
            } else {
                Ok(Some(values.join(", ")))
            }
        })
    }

    fn getSetCookie(&self) -> Result<Vec<String>, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = headers_entries(vm, host, obj)?;
            Ok(pairs
                .into_iter()
                .filter(|(k, _)| k == "set-cookie")
                .map(|(_, v)| v)
                .collect())
        })
    }

    fn has(&self, name: String) -> Result<bool, JsError> {
        let name = name.trim().to_ascii_lowercase();
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = headers_entries(vm, host, obj)?;
            Ok(pairs.iter().any(|(k, _)| *k == name))
        })
    }

    fn set(&self, name: String, value: String) -> Result<(), JsError> {
        let name = name.trim().to_ascii_lowercase();
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header(&name, &value) {
                return Ok(());
            }
            let pairs = headers_entries(vm, host, obj)?;
            let out = set_header_entry(pairs, &name, &value);
            headers_store(vm, host, obj, &out)
        })
    }
}

pub(super) fn headers_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::append(&binding, name, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn headers_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::delete(&binding, name)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn headers_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::get(&binding, name)?
    };
    value.into_js(vm, host)
}

pub(super) fn headers_get_set_cookie(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let values = {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::getSetCookie(&binding)?
    };
    let items: Vec<Value> = values.iter().map(|v| str_value(vm, v)).collect();
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn headers_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let found = {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::has(&binding, name)?
    };
    found.into_js(vm, host)
}

pub(super) fn headers_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    {
        let binding = HeadersBinding::new(vm, host, this);
        <HeadersBinding as HeadersIdl>::set(&binding, name, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn headers_for_each(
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
    let pairs = headers_entries(vm, host, obj)?;
    for (k, v) in pairs {
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        vm.call_value(callback, this_arg, &[value_val, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn headers_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let pairs = headers_entries(vm, host, obj)?;
    let mut items = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        match kind {
            0 => items.push(key_val),
            1 => items.push(value_val),
            _ => {
                let pair = make_js_array(vm, host, &[key_val, value_val], None);
                items.push(pair);
            }
        }
    }
    make_iterator(vm, host, items)
}

pub(super) fn headers_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 0)
}

pub(super) fn headers_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 1)
}

pub(super) fn headers_entries_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    headers_iterator(vm, host, this, 2)
}

wind_interface! {
    fn install_headers_proto(vm, host, proto) {
        ctor "Headers" => headers_ctor;
        method "append" => headers_append;
        method "delete" => headers_delete;
        method "get" => headers_get;
        method "getSetCookie" => headers_get_set_cookie;
        method "has" => headers_has;
        method "set" => headers_set;
        method "forEach" => headers_for_each;
        method "keys" => headers_keys;
        method "values" => headers_values;
        method "entries" => headers_entries_iter;
    }
}

pub(super) fn install_headers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.headers = Some(proto));
    install_headers_proto(vm, host, proto);
    install_symbol_method(vm, host, proto, "iterator", headers_entries_iter);
}
