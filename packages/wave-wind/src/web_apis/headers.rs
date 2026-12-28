// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Network byte/string helpers plus the `Headers` implementation.

use wind::builtins::typed_array::view::{view_parts, write_view_bytes};
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, get_own_property_desc, is_callable, own_property_keys};

use crate::binding_macros::IntoJs;
use crate::idl::BindingContext;
use crate::idl::types::HeadersIdl;
use crate::state::{install_data, make_js_array, make_proto, type_error, with_state_mut};
use crate::wind_interface;

use super::encoding::read_bytes_value;
use super::fetch::{is_forbidden_request_header, is_forbidden_request_header_name};
use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, get_hidden, get_hidden_string,
    get_prop_named, global_value, install_symbol_method, iter_self, new_object_with_proto,
    proto_of_global, registry_get, registry_set, set_hidden, str_value, this_obj, to_bool,
    value_to_number, value_to_string,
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
    if let Some(bytes) = object_bytes(vm, host, id) {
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
fn object_bytes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> Option<Vec<u8>> {
    match vm.heap.kind_of(id) {
        ObjectKind::ArrayBuffer => {
            let len = wind::builtins::typed_array::view::buffer_byte_len(vm, id);
            crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, id, 0, len)
        }
        ObjectKind::TypedArray => typed_array_bytes(vm, host, id),
        _ => None,
    }
}

fn typed_array_bytes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> Option<Vec<u8>> {
    let parts = view_parts(vm, id)?;
    let byte_len = match TypedArrayKind::from_code(parts.kind) {
        Some(kind) => (parts.length as usize).checked_mul(kind.elem_size() as usize)?,
        None if parts.kind == 0xFF => parts.length as usize,
        None => return None,
    };
    let start = parts.byte_offset as usize;
    let end = start.checked_add(byte_len)?;
    crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, parts.buffer, start, end)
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

fn sorted_combined_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let mut pairs = headers_entries(vm, host, obj)?;
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::with_capacity(pairs.len());
    let mut i = 0;
    while i < pairs.len() {
        let name = pairs[i].0.clone();
        if name == "set-cookie" {
            out.push((name, pairs[i].1.clone()));
            i += 1;
            continue;
        }
        let mut value = pairs[i].1.clone();
        i += 1;
        while i < pairs.len() && pairs[i].0 == name {
            value.push_str(", ");
            value.push_str(&pairs[i].1);
            i += 1;
        }
        out.push((name, value));
    }
    Ok(out)
}

pub(super) fn headers_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    pairs: &[(String, String)],
) -> Result<(), JsError> {
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (k, v) in pairs {
        flat.push(k.to_ascii_lowercase());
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
    define_hidden(vm, host, obj, "__ks_response_guard", Value::TRUE);
    Ok(obj)
}

fn is_http_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

fn normalize_header_name(name: &str) -> Result<String, JsError> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii() && is_http_token_char(c)) {
        return Err(type_error("Invalid header name"));
    }
    Ok(name.to_ascii_lowercase())
}

fn normalize_header_value(value: &str) -> Result<String, JsError> {
    if value.chars().any(|c| (c as u32) > 0xFF) {
        return Err(type_error("Header value contains invalid characters"));
    }
    let trimmed = value.trim_matches(['\t', '\n', '\r', ' ']);
    if trimmed.chars().any(|c| matches!(c, '\0' | '\n' | '\r')) {
        return Err(type_error("Header value contains invalid characters"));
    }
    Ok(trimmed.to_owned())
}

fn iterator_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Value>, JsError> {
    let symbol = global_value(vm, "Symbol");
    if !symbol.is_object() {
        return Ok(None);
    }
    let iterator_key = get_prop_named(vm, host, symbol, "iterator")?;
    let iter_fn = get_element(vm, host, value, iterator_key)?;
    if iter_fn.is_undefined() || iter_fn.is_null() {
        return Ok(None);
    }
    if !is_callable(vm, iter_fn) {
        return Err(type_error("Symbol.iterator is not callable"));
    }
    Ok(Some(iter_fn))
}

fn sequence_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Vec<Value>>, JsError> {
    if !value.is_object() {
        return Ok(None);
    }
    let Some(iter_fn) = iterator_method(vm, host, value)? else {
        return Ok(None);
    };
    let iterator = vm.call_value(iter_fn, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("Iterator is not an object"));
    }
    let next_fn = get_prop_named(vm, host, iterator, "next")?;
    if !is_callable(vm, next_fn) {
        return Err(type_error("Iterator has no callable next method"));
    }
    let mut out = Vec::new();
    loop {
        let step = vm.call_value(next_fn, iterator, &[], host)?;
        if !step.is_object() {
            return Err(type_error("Iterator result is not an object"));
        }
        let done = get_prop_named(vm, host, step, "done")?;
        if to_bool(vm, done) {
            break;
        }
        out.push(get_prop_named(vm, host, step, "value")?);
    }
    Ok(Some(out))
}

pub(super) fn headers_from_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
) -> Result<ObjectId, JsError> {
    if init.is_undefined() {
        return new_headers_object(vm, host, &[]);
    }
    if !init.is_object() {
        return Err(type_error("Headers init must be an object"));
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(items) = sequence_values(vm, host, init)? {
        for item in items {
            let Some(vals) = sequence_values(vm, host, item)? else {
                return Err(type_error("Headers init pair is not iterable"));
            };
            if vals.len() != 2 {
                return Err(type_error("Headers init pair must have length 2"));
            }
            let key = value_to_string(vm, host, vals[0])?;
            let name = normalize_header_name(&key)?;
            let raw_value = value_to_string(vm, host, vals[1])?;
            let value = normalize_header_value(&raw_value)?;
            pairs.push((name, value));
        }
    } else {
        let keys = own_property_keys(vm, host, init)?;
        let mut raw_pairs: Vec<(String, String)> = Vec::new();
        for key in keys {
            let Some(desc) = get_own_property_desc(vm, host, init, key)? else {
                continue;
            };
            if desc.enumerable != Some(true) {
                continue;
            }
            if key.is_symbol() {
                return Err(type_error("Cannot convert a Symbol value to a string"));
            }
            let key_text = if let Some(sid) = key.as_string() {
                vm.heap.strings.to_rust_string_lossy(sid)
            } else {
                value_to_string(vm, host, key)?
            };
            if key_text.chars().any(|c| (c as u32) > 0xFF) {
                return Err(type_error("Header name contains invalid characters"));
            }
            let prop_value = get_element(vm, host, init, key)?;
            let raw_value = value_to_string(vm, host, prop_value)?;
            if raw_value.chars().any(|c| (c as u32) > 0xFF) {
                return Err(type_error("Header value contains invalid characters"));
            }
            raw_pairs.push((key_text, raw_value));
        }
        for (key_text, raw_value) in raw_pairs {
            let name = normalize_header_name(&key_text)?;
            let value = normalize_header_value(&raw_value)?;
            pairs.push((name, value));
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
    define_hidden(vm, host, obj, "__ks_response_guard", Value::FALSE);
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

fn is_no_cors_guarded(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> bool {
    get_hidden(vm, host, obj, "__ks_no_cors_guard")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false)
}

fn is_response_guarded(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> bool {
    get_hidden(vm, host, obj, "__ks_response_guard")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false)
}

fn is_cors_safelisted_request_header_name(name: &str) -> bool {
    matches!(
        name,
        "accept" | "accept-language" | "content-language" | "content-type" | "range"
    )
}

fn is_cors_unsafe_header_byte(byte: u8) -> bool {
    (byte < 0x20 && byte != 0x09)
        || matches!(
            byte,
            0x22 | 0x28
                | 0x29
                | 0x3A
                | 0x3C
                | 0x3E
                | 0x3F
                | 0x40
                | 0x5B
                | 0x5C
                | 0x5D
                | 0x7B
                | 0x7D
                | 0x7F
        )
}

fn is_language_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
}

fn is_safelisted_content_type(value: &str) -> bool {
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
    )
}

fn is_simple_range_header_value(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("bytes=") else {
        return false;
    };
    let Some((start, end)) = rest.split_once('-') else {
        return false;
    };
    if start.is_empty() && end.is_empty() {
        return false;
    }
    if !start.bytes().all(|b| b.is_ascii_digit()) || !end.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if !start.is_empty() && !end.is_empty() {
        return match (start.parse::<u64>(), end.parse::<u64>()) {
            (Ok(s), Ok(e)) => s <= e,
            _ => false,
        };
    }
    true
}

fn is_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if !is_cors_safelisted_request_header_name(name) {
        return false;
    }
    let mut bytes = Vec::with_capacity(value.len());
    for ch in value.chars() {
        if (ch as u32) > 0xFF {
            return false;
        }
        bytes.push(ch as u8);
    }
    if bytes.len() > 128 {
        return false;
    }
    match name {
        "accept" => !bytes.iter().any(|&b| is_cors_unsafe_header_byte(b)),
        "accept-language" | "content-language" => bytes.iter().all(|&b| is_language_value_byte(b)),
        "content-type" => {
            !bytes.iter().any(|&b| is_cors_unsafe_header_byte(b))
                && is_safelisted_content_type(value)
        }
        "range" => is_simple_range_header_value(value),
        _ => false,
    }
}

fn cors_combined_value(pairs: &[(String, String)], name: &str, value: &str) -> String {
    let existing: Vec<&str> = pairs
        .iter()
        .filter(|(k, _)| k.as_str() == name)
        .map(|(_, v)| v.as_str())
        .collect();
    if existing.is_empty() {
        value.to_owned()
    } else {
        format!("{}, {value}", existing.join(", "))
    }
}

fn is_forbidden_response_header_name(name: &str) -> bool {
    matches!(name, "set-cookie" | "set-cookie2")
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
        let name = normalize_header_name(&name)?;
        let value = normalize_header_value(&value)?;
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header(&name, &value) {
                return Ok(());
            }
            if is_response_guarded(vm, host, obj) && is_forbidden_response_header_name(&name) {
                return Ok(());
            }
            let mut pairs = headers_entries(vm, host, obj)?;
            if is_no_cors_guarded(vm, host, obj) {
                let combined = cors_combined_value(&pairs, &name, &value);
                if !is_cors_safelisted_request_header(&name, &combined) {
                    return Ok(());
                }
            }
            pairs.push((name, value));
            headers_store(vm, host, obj, &pairs)
        })
    }

    fn delete(&self, name: String) -> Result<(), JsError> {
        let name = normalize_header_name(&name)?;
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header_name(&name) {
                return Ok(());
            }
            if is_response_guarded(vm, host, obj) && is_forbidden_response_header_name(&name) {
                return Ok(());
            }
            if is_no_cors_guarded(vm, host, obj) && !is_cors_safelisted_request_header_name(&name) {
                return Ok(());
            }
            let mut pairs = headers_entries(vm, host, obj)?;
            pairs.retain(|(k, _)| *k != name);
            headers_store(vm, host, obj, &pairs)
        })
    }

    fn get(&self, name: String) -> Result<Option<String>, JsError> {
        let name = normalize_header_name(&name)?;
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
        let name = normalize_header_name(&name)?;
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = headers_entries(vm, host, obj)?;
            Ok(pairs.iter().any(|(k, _)| *k == name))
        })
    }

    fn set(&self, name: String, value: String) -> Result<(), JsError> {
        let name = normalize_header_name(&name)?;
        let value = normalize_header_value(&value)?;
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            if is_request_guarded(vm, host, obj) && is_forbidden_request_header(&name, &value) {
                return Ok(());
            }
            if is_response_guarded(vm, host, obj) && is_forbidden_response_header_name(&name) {
                return Ok(());
            }
            if is_no_cors_guarded(vm, host, obj)
                && !is_cors_safelisted_request_header(&name, &value)
            {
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
    let pairs = sorted_combined_entries(vm, host, obj)?;
    for (k, v) in pairs {
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        vm.call_value(callback, this_arg, &[value_val, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

fn headers_iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let headers_value = get_hidden(vm, host, obj, "__ks_iter_headers")?;
    let Some(headers_id) = headers_value.as_object() else {
        return Err(type_error("Illegal invocation"));
    };
    let index = get_hidden(vm, host, obj, "__ks_iter_index")?
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    let kind = get_hidden(vm, host, obj, "__ks_iter_kind")?
        .as_i32()
        .unwrap_or(2);
    let entries = sorted_combined_entries(vm, host, headers_id)?;
    let result = new_object_with_proto(vm, None);
    if index >= entries.len() {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
        return Ok(Value::from_object(result));
    }
    let (key, value) = entries[index].clone();
    let key_val = str_value(vm, &key);
    let value_val = str_value(vm, &value);
    let item = match kind {
        0 => key_val,
        1 => value_val,
        _ => make_js_array(vm, host, &[key_val, value_val], None),
    };
    define_prop(vm, host, result, "value", item);
    define_prop(vm, host, result, "done", Value::FALSE);
    set_hidden(
        vm,
        host,
        obj,
        "__ks_iter_index",
        Value::from_i32((index + 1) as i32),
    )?;
    Ok(Value::from_object(result))
}

pub(super) fn headers_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let proto = registry_get(vm, host, "headersIterProto")?
        .as_object()
        .ok_or_else(|| type_error("Headers iterator prototype is missing"))?;
    let iter = new_object_with_proto(vm, Some(proto));
    define_hidden(vm, host, iter, "__ks_iter_headers", Value::from_object(obj));
    define_hidden(vm, host, iter, "__ks_iter_index", Value::from_i32(0));
    define_hidden(vm, host, iter, "__ks_iter_kind", Value::from_i32(kind));
    Ok(Value::from_object(iter))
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
    let parent = proto_of_global(vm, host, "Iterator").ok().flatten();
    let iter_proto = make_proto(vm, parent);
    let next_atom = vm.intern("next");
    let next_fn = vm.register_native(next_atom, headers_iter_next);
    install_data(vm, host, iter_proto, "next", next_fn, true, true, true);
    install_symbol_method(vm, host, iter_proto, "iterator", iter_self);
    let _ = registry_set(vm, host, "headersIterProto", Value::from_object(iter_proto));
    crate::register_late_install(install_request_no_cors_marker);
}

fn install_request_no_cors_marker(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let _ = vm.eval_source(REQUEST_NO_CORS_WRAPPER_JS, host);
}

const REQUEST_NO_CORS_WRAPPER_JS: &str = r#"(function(g){
var Orig = g.Request;
if (typeof Orig !== "function" || Orig.__ks_no_cors_wrapped) { return; }
function KsRequest(input, init) {
  if (!(this instanceof KsRequest)) {
    throw new TypeError("Failed to construct 'Request': Please use the 'new' operator");
  }
  var r = new Orig(input, init);
  try {
    if (r && r.mode === "no-cors" && r.headers) {
      Object.defineProperty(r.headers, "__ks_no_cors_guard", {
        value: true, configurable: true
      });
    }
  } catch (e) {}
  return r;
}
KsRequest.prototype = Orig.prototype;
try {
  Object.defineProperty(Orig.prototype, "constructor", {
    value: KsRequest, writable: true, configurable: true
  });
} catch (e) {}
Object.defineProperty(KsRequest, "name", { value: "Request", configurable: true });
Object.defineProperty(KsRequest, "length", { value: Orig.length, configurable: true });
var names = Object.getOwnPropertyNames(Orig);
for (var i = 0; i < names.length; i++) {
  var k = names[i];
  if (k === "prototype" || k === "length" || k === "name") { continue; }
  try {
    Object.defineProperty(KsRequest, k, Object.getOwnPropertyDescriptor(Orig, k));
  } catch (e) {}
}
Object.defineProperty(KsRequest, "__ks_no_cors_wrapped", { value: true });
g.Request = KsRequest;
})(globalThis);"#;
