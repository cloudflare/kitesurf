// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Base64, `TextEncoder`, `TextDecoder` and `structuredClone` bindings.

use rustc_hash::FxHashMap;
use wind::error::{ErrorKind, JsError};
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{
    Vm, get_element, get_property, is_callable, own_property_keys, set_element, set_property,
};

use crate::state::{make_js_array, make_proto, type_error};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_prop, define_str_prop, get_prop_bool,
    get_prop_named, global_value, new_object_with_proto, opt_string, proto_of_global, str_value,
    value_to_number,
};
use super::event_init::init_bool;

// ---------------------------------------------------------------------------
// Base64, TextEncoder, TextDecoder, structuredClone
// ---------------------------------------------------------------------------

pub(super) const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(super) fn base64_decode_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(super) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !cleaned.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let c0 = base64_decode_char(chunk[0])?;
        let c1 = base64_decode_char(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let c2 = if pad2 {
            0
        } else {
            base64_decode_char(chunk[2])?
        };
        let c3 = if pad3 {
            0
        } else {
            base64_decode_char(chunk[3])?
        };
        let n = ((c0 as u32) << 18) | ((c1 as u32) << 12) | ((c2 as u32) << 6) | (c3 as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}

pub(super) fn btoa_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let mut bytes = Vec::with_capacity(input.len());
    for c in input.chars() {
        let code = c as u32;
        if code > 255 {
            return Err(JsError::new(ErrorKind::Error, "InvalidCharacterError"));
        }
        bytes.push(code as u8);
    }
    let encoded = base64_encode(&bytes);
    Ok(str_value(vm, &encoded))
}

pub(super) fn atob_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let bytes = base64_decode(&input)
        .ok_or_else(|| JsError::new(ErrorKind::Error, "InvalidCharacterError"))?;
    let text: String = bytes.into_iter().map(|b| b as char).collect();
    Ok(str_value(vm, &text))
}

pub(super) fn make_uint8_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let array =
        vm.construct_value_with_target(host, ctor, &[Value::from_u32(bytes.len() as u32)], ctor)?;
    for (i, &byte) in bytes.iter().enumerate() {
        set_element(
            vm,
            host,
            array,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    Ok(array)
}

pub(super) fn read_bytes_value(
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
    if !value.is_object() {
        return Ok(Vec::new());
    }
    let length = get_prop_named(vm, host, value, "length").ok();
    if let Some(len_val) = length
        && !len_val.is_undefined()
        && (len_val.is_number() || len_val.is_i32())
    {
        let len = value_to_number(vm, host, len_val).unwrap_or(0.0).max(0.0) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
            let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
            out.push(n as u8);
        }
        return Ok(out);
    }
    let byte_len = get_prop_named(vm, host, value, "byteLength").ok();
    if let Some(bl) = byte_len
        && !bl.is_undefined()
    {
        let ctor = global_value(vm, "Uint8Array");
        if ctor.is_object()
            && let Ok(view) = vm.construct_value_with_target(host, ctor, &[value], ctor)
        {
            return read_bytes_value(vm, host, view);
        }
    }
    Ok(Vec::new())
}

pub(super) fn text_encoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "TextEncoder")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "encoding", "utf-8");
    Ok(Value::from_object(obj))
}

pub(super) fn text_encoder_encode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    make_uint8_array(vm, host, text.as_bytes())
}

pub(super) fn text_encoder_encode_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_string(vm, host, args, 0)?;
    let dest = arg(args, 1);
    let bytes = text.as_bytes();
    let cap = array_len(vm, host, dest);
    let written = bytes.len().min(cap);
    for (i, &byte) in bytes.iter().take(written).enumerate() {
        set_element(
            vm,
            host,
            dest,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    let result = new_object_with_proto(vm, None);
    define_prop(
        vm,
        host,
        result,
        "read",
        Value::from_u32(text.chars().count() as u32),
    );
    define_prop(vm, host, result, "written", Value::from_u32(written as u32));
    Ok(Value::from_object(result))
}

pub(super) fn text_decoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "TextDecoder")?;
    let obj = new_object_with_proto(vm, proto);
    let label = opt_string(vm, host, args, 0)?
        .unwrap_or_else(|| "utf-8".to_owned())
        .to_ascii_lowercase();
    let options = arg(args, 1);
    let fatal = init_bool(vm, host, options, "fatal", false)?;
    let ignore_bom = init_bool(vm, host, options, "ignoreBOM", false)?;
    define_str_prop(vm, host, obj, "encoding", &label);
    define_prop(vm, host, obj, "fatal", bool_val(fatal));
    define_prop(vm, host, obj, "ignoreBOM", bool_val(ignore_bom));
    Ok(Value::from_object(obj))
}

pub(super) fn text_decoder_decode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg(args, 0);
    let bytes = if input.is_undefined() {
        Vec::new()
    } else {
        read_bytes_value(vm, host, input)?
    };
    let fatal = get_prop_bool(vm, host, this, "fatal");
    let ignore_bom = get_prop_bool(vm, host, this, "ignoreBOM");
    let mut text = match std::str::from_utf8(&bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            if fatal {
                return Err(type_error("The encoded data was not valid"));
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };
    if !ignore_bom && let Some(rest) = text.strip_prefix('\u{FEFF}') {
        text = rest.to_owned();
    }
    Ok(str_value(vm, &text))
}

wind_interface! {
    fn install_text_encoder_proto(vm, host, proto) {
        ctor "TextEncoder" => text_encoder_ctor;
        method "encode" => text_encoder_encode;
        method "encodeInto" => text_encoder_encode_into;
    }
}

wind_interface! {
    fn install_text_decoder_proto(vm, host, proto) {
        ctor "TextDecoder" => text_decoder_ctor;
        method "decode" => text_decoder_decode;
    }
}

pub(super) fn install_text_codecs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let encoder_proto = make_proto(vm, None);
    install_text_encoder_proto(vm, host, encoder_proto);
    let decoder_proto = make_proto(vm, None);
    install_text_decoder_proto(vm, host, decoder_proto);
}

pub(super) fn structured_clone_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if !value.is_object() {
        return Ok(value);
    }
    let Some(id) = value.as_object() else {
        return Ok(value);
    };
    if let Some(&existing) = seen.get(&id.raw()) {
        return Ok(existing);
    }
    let kind = vm.heap.kind_of(id);
    if is_callable(vm, value) {
        return Err(JsError::new(
            ErrorKind::Error,
            "DataCloneError: function cannot be cloned",
        ));
    }
    match kind {
        ObjectKind::Array => {
            let len = array_len(vm, host, value);
            let array = make_js_array(vm, host, &[], None);
            seen.insert(id.raw(), array);
            for i in 0..len {
                let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                set_element(vm, host, array, Value::from_i32(i as i32), cloned, false)?;
            }
            Ok(array)
        }
        ObjectKind::ArrayBuffer | ObjectKind::TypedArray => {
            let bytes = read_bytes_value(vm, host, value)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            if kind == ObjectKind::ArrayBuffer {
                let buffer = get_prop_named(vm, host, view, "buffer")?;
                seen.insert(id.raw(), buffer);
                Ok(buffer)
            } else {
                let ctor = get_prop_named(vm, host, value, "constructor")?;
                let len = array_len(vm, host, value);
                if ctor.is_object()
                    && is_callable(vm, ctor)
                    && let Ok(clone) = vm.construct_value_with_target(
                        host,
                        ctor,
                        &[Value::from_u32(len as u32)],
                        ctor,
                    )
                {
                    seen.insert(id.raw(), clone);
                    for i in 0..len {
                        let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                        let _ =
                            set_element(vm, host, clone, Value::from_i32(i as i32), item, false);
                    }
                    return Ok(clone);
                }
                seen.insert(id.raw(), view);
                Ok(view)
            }
        }
        ObjectKind::Date => {
            let get_time = get_prop_named(vm, host, value, "getTime")?;
            let time = vm.call_value(get_time, value, &[], host)?;
            let date_ctor = global_value(vm, "Date");
            vm.construct_value_with_target(host, date_ctor, &[time], date_ctor)
        }
        ObjectKind::Host | ObjectKind::DomNode => Ok(value),
        _ => {
            let clone_id = {
                let __p = vm.intrinsics.object_proto;
                new_object_with_proto(vm, __p)
            };
            let clone = Value::from_object(clone_id);
            seen.insert(id.raw(), clone);
            let keys = own_property_keys(vm, host, value)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let item = get_property(vm, host, value, atom)?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                let _ = set_property(vm, host, clone, atom, cloned, false);
            }
            Ok(clone)
        }
    }
}

pub(super) fn structured_clone_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut seen = FxHashMap::default();
    structured_clone_inner(vm, host, arg(args, 0), &mut seen)
}
