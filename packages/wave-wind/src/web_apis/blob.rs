// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Blob`, `File` and `FileReader` bindings.

use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element};

use crate::state::{install_ctor, install_method, make_proto, with_state};

use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, define_str_prop, get_hidden,
    get_prop_named, get_prop_str, is_array_value, new_object_with_proto, opt_string,
    promise_resolve, proto_of_global, set_prop_named, str_value, this_obj, value_to_number,
    value_to_string,
};
use super::event_init::{init_number, init_string};
use super::encoding::{base64_encode, make_uint8_array, read_bytes_value};
use super::headers::{body_to_bytes, bytes_to_js_array, js_array_to_bytes};
use super::xhr::xhr_dispatch;

// Blob, File, FileReader

pub(super) fn collect_blob_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parts: Value,
) -> Result<Vec<u8>, JsError> {
    let mut out = Vec::new();
    if parts.is_nullish() {
        return Ok(out);
    }
    let append_part = |vm: &mut Vm,
                       host: &mut dyn HostHooks<Vm>,
                       part: Value,
                       out: &mut Vec<u8>|
     -> Result<(), JsError> {
        if part.is_string() {
            let text = value_to_string(vm, host, part)?;
            out.extend_from_slice(text.as_bytes());
            return Ok(());
        }
        if let Some(id) = part.as_object() {
            if let Ok(bytes) = get_hidden(vm, host, id, "__ks_blob_bytes")
                && bytes.is_object()
            {
                let data = js_array_to_bytes(vm, host, bytes)?;
                out.extend_from_slice(&data);
                return Ok(());
            }
            let kind = vm.heap.kind_of(id);
            if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
                let data = read_bytes_value(vm, host, part)?;
                out.extend_from_slice(&data);
                return Ok(());
            }
        }
        let text = value_to_string(vm, host, part)?;
        out.extend_from_slice(text.as_bytes());
        Ok(())
    };
    if is_array_value(vm, host, parts) {
        let len = array_len(vm, host, parts);
        for i in 0..len {
            let part = get_element(vm, host, parts, Value::from_i32(i as i32))?;
            append_part(vm, host, part, &mut out)?;
        }
    } else {
        append_part(vm, host, parts, &mut out)?;
    }
    Ok(out)
}

pub(super) fn new_blob_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
    content_type: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Blob")?;
    let obj = new_object_with_proto(vm, proto);
    let type_text = content_type.to_ascii_lowercase();
    define_str_prop(vm, host, obj, "type", &type_text);
    define_prop(vm, host, obj, "size", Value::from_u32(bytes.len() as u32));
    let data = bytes_to_js_array(vm, host, bytes);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(obj)
}

pub(super) fn blob_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parts = arg(args, 0);
    let options = arg(args, 1);
    let bytes = collect_blob_parts(vm, host, parts)?;
    let content_type = init_string(vm, host, options, "type", "")?;
    let content_type_text = value_to_string(vm, host, content_type)?;
    let obj = new_blob_object(vm, host, &bytes, &content_type_text)?;
    Ok(Value::from_object(obj))
}

pub(super) fn file_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parts = arg(args, 0);
    let name = arg_string(vm, host, args, 1)?;
    let options = arg(args, 2);
    let bytes = collect_blob_parts(vm, host, parts)?;
    let content_type = init_string(vm, host, options, "type", "")?;
    let content_type_text = value_to_string(vm, host, content_type)?;
    let last_modified = init_number(vm, host, options, "lastModified", 0.0)?;
    let proto = proto_of_global(vm, host, "File")?;
    let obj = new_object_with_proto(vm, proto);
    let type_text = content_type_text.to_ascii_lowercase();
    define_str_prop(vm, host, obj, "name", &name);
    define_prop(
        vm,
        host,
        obj,
        "lastModified",
        Value::from_number(last_modified),
    );
    define_str_prop(vm, host, obj, "type", &type_text);
    define_prop(vm, host, obj, "size", Value::from_u32(bytes.len() as u32));
    let data = bytes_to_js_array(vm, host, &bytes);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(Value::from_object(obj))
}

pub(super) fn blob_bytes_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_blob_bytes")?;
    js_array_to_bytes(vm, host, value)
}

pub(super) fn blob_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

pub(super) fn blob_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

pub(super) fn blob_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    promise_resolve(vm, host, view)
}

pub(super) fn blob_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let len = bytes.len() as i64;
    let start_raw = if arg(args, 0).is_undefined() {
        0.0
    } else {
        value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0)
    };
    let end_raw = if arg(args, 1).is_undefined() {
        len as f64
    } else {
        value_to_number(vm, host, arg(args, 1)).unwrap_or(len as f64)
    };
    let mut start = start_raw as i64;
    let mut end = end_raw as i64;
    if start < 0 {
        start = (len + start).max(0);
    }
    if end < 0 {
        end = (len + end).max(0);
    }
    let start = start.clamp(0, len) as usize;
    let end = end.clamp(0, len) as usize;
    let slice: &[u8] = if start <= end {
        &bytes[start..end]
    } else {
        &[]
    };
    let content_type = opt_string(vm, host, args, 2)?.unwrap_or_default();
    let blob = new_blob_object(vm, host, slice, &content_type)?;
    Ok(Value::from_object(blob))
}

pub(super) fn install_blob(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let blob_proto = make_proto(vm, None);
    install_ctor(vm, host, "Blob", blob_proto, blob_ctor);
    install_method(vm, host, blob_proto, "text", blob_text);
    install_method(vm, host, blob_proto, "arrayBuffer", blob_array_buffer);
    install_method(vm, host, blob_proto, "bytes", blob_bytes);
    install_method(vm, host, blob_proto, "slice", blob_slice);
    let file_proto = make_proto(vm, Some(blob_proto));
    install_ctor(vm, host, "File", file_proto, file_ctor);
}

pub(super) fn filereader_read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    mode: &str,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let blob = arg(args, 0);
    let bytes = body_to_bytes(vm, host, blob)?;
    let result = match mode {
        "text" => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            str_value(vm, &text)
        }
        "dataurl" => {
            let content_type = if blob.is_object() {
                let t = get_prop_str(vm, host, blob, "type");
                if t.is_empty() {
                    "application/octet-stream".to_owned()
                } else {
                    t
                }
            } else {
                "application/octet-stream".to_owned()
            };
            let encoded = format!("data:{content_type};base64,{}", base64_encode(&bytes));
            str_value(vm, &encoded)
        }
        "arraybuffer" => {
            let view = make_uint8_array(vm, host, &bytes)?;
            get_prop_named(vm, host, view, "buffer").unwrap_or(Value::NULL)
        }
        _ => {
            let text: String = bytes.into_iter().map(|b| b as char).collect();
            str_value(vm, &text)
        }
    };
    let _ = set_prop_named(vm, host, this, "result", result);
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(2));
    xhr_dispatch(vm, host, obj, "load");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

pub(super) fn filereader_read_as_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "text")
}

pub(super) fn filereader_read_as_data_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "dataurl")
}

pub(super) fn filereader_read_as_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "arraybuffer")
}

pub(super) fn filereader_read_as_binary_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    filereader_read(vm, host, this, args, "binary")
}

pub(super) fn filereader_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
    xhr_dispatch(vm, host, obj, "abort");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

pub(super) fn install_file_reader(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    install_ctor(vm, host, "FileReader", proto, file_reader_ctor);
    install_method(vm, host, proto, "readAsText", filereader_read_as_text);
    install_method(
        vm,
        host,
        proto,
        "readAsDataURL",
        filereader_read_as_data_url,
    );
    install_method(
        vm,
        host,
        proto,
        "readAsArrayBuffer",
        filereader_read_as_array_buffer,
    );
    install_method(
        vm,
        host,
        proto,
        "readAsBinaryString",
        filereader_read_as_binary_string,
    );
    install_method(vm, host, proto, "abort", filereader_abort);
}

pub(super) fn file_reader_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "FileReader")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    define_prop(vm, host, obj, "result", Value::NULL);
    define_prop(vm, host, obj, "error", Value::NULL);
    for name in [
        "onload",
        "onloadend",
        "onerror",
        "onloadstart",
        "onprogress",
        "onabort",
    ] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    Ok(Value::from_object(obj))
}
