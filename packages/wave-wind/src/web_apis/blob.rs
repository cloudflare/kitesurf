// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Blob`, `File` and `FileReader` bindings.

use std::sync::Mutex;

use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, get_own_property_desc, is_callable};

use crate::binding_macros::{FromJs, IntoJs};
use crate::idl::BindingContext;
use crate::idl::types::{BlobIdl, BlobPropertyBag, EndingType, FilePropertyBag};
use crate::state::{install_method, make_proto, type_error, with_state, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, define_str_prop, get_global_prop,
    get_hidden, get_prop_named, get_prop_str, global_value, is_array_value, new_object_with_proto,
    promise_resolve, proto_of_global, set_prop_named, str_value, this_obj, value_to_string,
};
use super::encoding::{base64_encode, make_uint8_array, read_bytes_value};
use super::headers::{body_to_bytes, bytes_to_uint8_array, js_array_to_bytes};
use super::xhr::xhr_dispatch;

// Blob, File, FileReader

struct BlobUrlEntry {
    url: String,
    content_type: String,
    bytes: Vec<u8>,
}

static BLOB_URLS: Mutex<Vec<BlobUrlEntry>> = Mutex::new(Vec::new());

fn blob_url_store() -> std::sync::MutexGuard<'static, Vec<BlobUrlEntry>> {
    BLOB_URLS.lock().unwrap_or_else(|err| err.into_inner())
}

fn sanitize_blob_type(content_type: &str) -> String {
    let trimmed = content_type.trim_matches(['\t', '\n', '\x0C', '\r', ' ']);
    if trimmed.is_empty() || !trimmed.chars().all(|c| (' '..='~').contains(&c)) {
        return String::new();
    }
    let essence = trimmed.split(';').next().unwrap_or("").trim();
    let valid = essence
        .split_once('/')
        .is_some_and(|(kind, subtype)| !kind.is_empty() && !subtype.is_empty());
    if !valid {
        return String::new();
    }
    trimmed.to_ascii_lowercase()
}

pub(super) fn blob_url_lookup(url: &str) -> Option<(String, Vec<u8>)> {
    let key = url.split('#').next().unwrap_or(url);
    let guard = blob_url_store();
    guard
        .iter()
        .find(|entry| entry.url == key)
        .map(|entry| (entry.content_type.clone(), entry.bytes.clone()))
}

fn blob_create_object_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let blob = arg(args, 0);
    let Some(id) = blob.as_object() else {
        return Err(type_error(
            "Failed to execute 'createObjectURL': argument is not a Blob",
        ));
    };
    let bytes_val = get_hidden(vm, host, id, "__ks_blob_bytes")?;
    if !bytes_val.is_object() {
        return Err(type_error(
            "Failed to execute 'createObjectURL': argument is not a Blob",
        ));
    }
    let bytes = js_array_to_bytes(vm, host, bytes_val)?;
    let content_type = get_prop_str(vm, host, blob, "type");
    let random = with_state_mut(|s| s.next_random_u64());
    let url = format!("blob:https://kitesurf.invalid/{random:016x}");
    let mut store = blob_url_store();
    store.push(BlobUrlEntry {
        url: url.clone(),
        content_type,
        bytes,
    });
    Ok(str_value(vm, &url))
}

fn blob_revoke_object_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = arg_string(vm, host, args, 0)?;
    let mut store = blob_url_store();
    store.retain(|entry| entry.url != url);
    Ok(Value::UNDEFINED)
}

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
    let type_text = sanitize_blob_type(content_type);
    let type_value = str_value(vm, &type_text);
    define_hidden(vm, host, obj, "__ks_blob_type", type_value);
    let data = bytes_to_uint8_array(vm, host, bytes);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(obj)
}

fn blob_property_bag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> Result<(String, EndingType), JsError> {
    let bag = BlobPropertyBag::from_js(vm, host, options)?;
    Ok((bag.r#type, bag.endings))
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
    let (content_type_text, _endings) = blob_property_bag(vm, host, options)?;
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
    let options_value = arg(args, 2);
    let bytes = collect_blob_parts(vm, host, parts)?;
    let options = FilePropertyBag::from_js(vm, host, options_value)?;
    let proto = proto_of_global(vm, host, "File")?;
    let obj = new_object_with_proto(vm, proto);
    let type_text = sanitize_blob_type(&options.r#type);
    define_str_prop(vm, host, obj, "name", &name);
    let last_modified = options.lastModified.unwrap_or(0) as f64;
    define_prop(
        vm,
        host,
        obj,
        "lastModified",
        Value::from_number(last_modified),
    );
    let type_value = str_value(vm, &type_text);
    define_hidden(vm, host, obj, "__ks_blob_type", type_value);
    let data = bytes_to_uint8_array(vm, host, &bytes);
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

fn blob_stream_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    helper: &str,
) -> Result<Value, JsError> {
    let bytes = blob_bytes_of(vm, host, this)?;
    let maker = get_global_prop(vm, host, helper)?;
    if !is_callable(vm, maker) {
        return Err(type_error("ReadableStream is not supported"));
    }
    let array = bytes_to_uint8_array(vm, host, &bytes);
    vm.call_value(maker, Value::UNDEFINED, &[array], host)
}

/// Zero-heap receiver for the generated `BlobIdl` trait.
struct BlobBinding<'a> {
    ctx: BindingContext<'a>,
    this: Value,
}

impl<'a> BlobBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>, this: Value) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
            this,
        }
    }
}

#[allow(non_snake_case)]
impl BlobIdl for BlobBinding<'_> {
    fn size(&self) -> Result<u64, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let bytes = get_hidden(vm, host, obj, "__ks_blob_bytes")?;
            if !bytes.is_object() {
                return Err(type_error("Illegal invocation"));
            }
            Ok(js_array_to_bytes(vm, host, bytes)?.len() as u64)
        })
    }

    fn r#type(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let key = crate::strings::intern_js_str(vm, "type");
            if let Some(desc) = get_own_property_desc(vm, host, self.this, key)?
                && let Some(value) = desc.value
            {
                return value_to_string(vm, host, value);
            }
            let obj = this_obj(self.this)?;
            let value = get_hidden(vm, host, obj, "__ks_blob_type")?;
            if value.is_undefined() {
                return Err(type_error("Illegal invocation"));
            }
            value_to_string(vm, host, value)
        })
    }

    fn slice(
        &self,
        start: Option<i64>,
        end: Option<i64>,
        contentType: Option<String>,
    ) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let bytes = blob_bytes_of(vm, host, self.this)?;
            let len = bytes.len() as i64;
            let mut start = start.unwrap_or(0);
            let mut end = end.unwrap_or(len);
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
            let content_type = contentType.unwrap_or_default();
            let blob = new_blob_object(vm, host, slice, &content_type)?;
            Ok(Value::from_object(blob))
        })
    }

    fn stream(&self) -> Result<Value, JsError> {
        self.ctx
            .with(|vm, host| blob_stream_value(vm, host, self.this, "__ks_makeByteStream"))
    }

    fn text(&self) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let bytes = blob_bytes_of(vm, host, self.this)?;
            let body: &[u8] = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                &bytes[3..]
            } else {
                &bytes
            };
            let text = String::from_utf8_lossy(body).into_owned();
            let value = str_value(vm, &text);
            promise_resolve(vm, host, value)
        })
    }

    fn arrayBuffer(&self) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let bytes = blob_bytes_of(vm, host, self.this)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            let buffer = get_prop_named(vm, host, view, "buffer")?;
            promise_resolve(vm, host, buffer)
        })
    }

    fn textStream(&self) -> Result<Value, JsError> {
        self.ctx
            .with(|vm, host| blob_stream_value(vm, host, self.this, "__ks_makeTextStream"))
    }

    fn bytes(&self) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let bytes = blob_bytes_of(vm, host, self.this)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            promise_resolve(vm, host, view)
        })
    }
}

fn blob_size_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::size(&binding)?
    };
    value.into_js(vm, host)
}

fn blob_type_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::r#type(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn blob_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::text(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn blob_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::arrayBuffer(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn blob_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::bytes(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn blob_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let start = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(i64::from_js(vm, host, arg(args, 0))?)
    };
    let end = if arg(args, 1).is_undefined() {
        None
    } else {
        Some(i64::from_js(vm, host, arg(args, 1))?)
    };
    let content_type = Option::<String>::from_js(vm, host, arg(args, 2))?;
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::slice(&binding, start, end, content_type)?
    };
    value.into_js(vm, host)
}

fn blob_stream(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::stream(&binding)?
    };
    value.into_js(vm, host)
}

fn blob_text_stream(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = BlobBinding::new(vm, host, this);
        <BlobBinding as BlobIdl>::textStream(&binding)?
    };
    value.into_js(vm, host)
}

wind_interface! {
    fn install_blob_proto(vm, host, proto) {
        ctor "Blob" => blob_ctor;
        readonly "size" => blob_size_get;
        readonly "type" => blob_type_get;
        method "text" => blob_text;
        method "arrayBuffer" => blob_array_buffer;
        method "bytes" => blob_bytes;
        method "slice" => blob_slice;
        method "stream" => blob_stream;
        method "textStream" => blob_text_stream;
    }
}

wind_interface! {
    fn install_file_proto(vm, host, proto) {
        ctor "File" => file_ctor;
    }
}

const BLOB_STREAM_HELPERS_JS: &str = r#"(function(g){
g.__ks_makeTextStream=function(bytes){
var text=new TextDecoder().decode(new Uint8Array(bytes));
return new g.ReadableStream({start:function(c){
if(text.length>0){c.enqueue(text);}
c.close();
}});};
})(globalThis);"#;

pub(super) fn install_blob(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let blob_proto = make_proto(vm, None);
    install_blob_proto(vm, host, blob_proto);
    let file_proto = make_proto(vm, Some(blob_proto));
    install_file_proto(vm, host, file_proto);
    let _ = vm.eval_source(BLOB_STREAM_HELPERS_JS, host);
    if let Some(url_ctor) = global_value(vm, "URL").as_object() {
        install_method(
            vm,
            host,
            url_ctor,
            "createObjectURL",
            blob_create_object_url,
        );
        install_method(
            vm,
            host,
            url_ctor,
            "revokeObjectURL",
            blob_revoke_object_url,
        );
    }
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

wind_interface! {
    fn install_file_reader_proto(vm, host, proto) {
        ctor "FileReader" => file_reader_ctor;
        method "readAsText" => filereader_read_as_text;
        method "readAsDataURL" => filereader_read_as_data_url;
        method "readAsArrayBuffer" => filereader_read_as_array_buffer;
        method "readAsBinaryString" => filereader_read_as_binary_string;
        method "abort" => filereader_abort;
    }
}

pub(super) fn install_file_reader(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    install_file_reader_proto(vm, host, proto);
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
