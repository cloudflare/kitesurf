// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Request`, `Response` and `fetch` bindings.

use url::Url;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable};

use crate::state::{
    PendingFetch, install_accessor, install_ctor, install_method, make_proto, type_error,
    with_state, with_state_mut,
};

use super::encoding::base64_decode;
use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    define_str_prop, get_global_prop, get_hidden, get_prop_bool, get_prop_named, get_prop_str,
    global_object_id, global_value, json_parse, json_stringify, new_object_with_proto,
    promise_reject, promise_resolve, proto_of_global, set_hidden, str_value, this_obj, to_bool,
    value_to_number, value_to_string,
};
use super::headers::{
    body_to_bytes, bytes_to_uint8_array, headers_entries, headers_from_init, new_headers_object,
    value_to_bytes,
};
use super::blob::{blob_url_lookup, new_blob_object};
use super::dom_exception::new_abort_signal;

struct ResponseMeta<'a> {
    url: &'a str,
    status: u16,
    status_text: &'a str,
    response_type: &'a str,
    null_body: bool,
}

fn is_null_body_status(status: u16) -> bool {
    matches!(status, 101 | 204 | 205 | 304)
}

fn type_error_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    message: &str,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "TypeError");
    let msg = str_value(vm, message);
    if ctor.is_object() {
        return vm.construct_value_with_target(host, ctor, &[msg], ctor);
    }
    Ok(msg)
}

fn decode_utf8_text(bytes: &[u8]) -> String {
    let body = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };
    String::from_utf8_lossy(body).into_owned()
}

fn clean_url(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

pub(super) fn is_forbidden_request_header_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || lower.starts_with("proxy-")
        || lower.starts_with("sec-")
}

pub(super) fn is_forbidden_request_header(name: &str, value: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if is_forbidden_request_header_name(&lower) {
        return true;
    }
    if !matches!(
        lower.as_str(),
        "x-http-method-override" | "x-http-method" | "x-method-override"
    ) {
        return false;
    }
    value.split(',').any(|token| {
        matches!(
            token.trim().to_ascii_uppercase().as_str(),
            "TRACE" | "TRACK" | "CONNECT"
        )
    })
}

fn filter_request_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    headers: ObjectId,
) -> Result<ObjectId, JsError> {
    let pairs = headers_entries(vm, host, headers)?;
    let filtered: Vec<(String, String)> = pairs
        .into_iter()
        .filter(|(name, value)| !is_forbidden_request_header(name, value))
        .collect();
    let obj = new_headers_object(vm, host, &filtered)?;
    set_hidden(vm, host, obj, "__ks_request_guard", Value::TRUE)?;
    Ok(obj)
}

fn buffer_view_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Vec<u8>>, JsError> {
    let Some(id) = value.as_object() else {
        return Ok(None);
    };
    let kind = vm.heap.kind_of(id);
    if !matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
        return Ok(None);
    }
    let len_val = get_prop_named(vm, host, value, "byteLength")?;
    let byte_len = value_to_number(vm, host, len_val).unwrap_or(0.0).max(0.0) as usize;
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Ok(None);
    }
    let args: Vec<Value> = if kind == ObjectKind::ArrayBuffer {
        vec![value]
    } else {
        let buffer = get_prop_named(vm, host, value, "buffer")?;
        let offset = get_prop_named(vm, host, value, "byteOffset")
            .ok()
            .and_then(|v| value_to_number(vm, host, v).ok())
            .unwrap_or(0.0)
            .max(0.0);
        vec![
            buffer,
            Value::from_number(offset),
            Value::from_u32(byte_len as u32),
        ]
    };
    let Ok(view) = vm.construct_value_with_target(host, ctor, &args, ctor) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(byte_len);
    for i in 0..byte_len {
        let item = get_element(vm, host, view, Value::from_i32(i as i32))?;
        let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
        out.push(n as u8);
    }
    Ok(Some(out))
}

fn cross_origin_url(resolved: &str, page_origin: &str) -> bool {
    if page_origin.is_empty() || page_origin == "null" {
        return false;
    }
    if resolved.starts_with("data:") || resolved.starts_with("blob:") {
        return false;
    }
    let Ok(url) = Url::parse(resolved) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    url.origin().ascii_serialization() != page_origin
}

fn response_type_for(resolved: &str, page_origin: &str, mode: &str) -> &'static str {
    if !cross_origin_url(resolved, page_origin) {
        return "basic";
    }
    if mode == "no-cors" { "opaque" } else { "cors" }
}

fn resolve_referrer(
    page_url: &str,
    target_url: &str,
    referrer: &str,
    policy: &str,
) -> Option<String> {
    if referrer == "no-referrer" || referrer.is_empty() {
        return None;
    }
    let page = Url::parse(page_url).ok()?;
    let mut source = if referrer == "about:client" {
        page
    } else {
        page.join(referrer).ok()?
    };
    let target = Url::parse(target_url).ok()?;
    if !matches!(source.scheme(), "http" | "https") {
        return None;
    }
    let _ = source.set_username("");
    let _ = source.set_password(None);
    source.set_fragment(None);
    let origin = source.origin().ascii_serialization();
    let target_origin = target.origin().ascii_serialization();
    let same_origin = origin != "null" && origin == target_origin;
    let downgrade = source.scheme() == "https" && target.scheme() == "http";
    let full = source.to_string();
    let normalized = policy.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "no-referrer" => None,
        "no-referrer-when-downgrade" => {
            if downgrade {
                None
            } else {
                Some(full)
            }
        }
        "same-origin" => {
            if same_origin {
                Some(full)
            } else {
                None
            }
        }
        "origin" => Some(origin),
        "strict-origin" => {
            if downgrade {
                None
            } else {
                Some(origin)
            }
        }
        "origin-when-cross-origin" => {
            if same_origin {
                Some(full)
            } else {
                Some(origin)
            }
        }
        "unsafe-url" => Some(full),
        _ => {
            if same_origin {
                Some(full)
            } else if downgrade {
                None
            } else {
                Some(origin)
            }
        }
    }
}

fn headers_content_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<String, JsError> {
    let headers = get_prop_named(vm, host, this, "headers")?;
    let Some(id) = headers.as_object() else {
        return Ok(String::new());
    };
    let pairs = headers_entries(vm, host, id)?;
    Ok(pairs
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v)
        .unwrap_or_default())
}

fn hidden_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    default: bool,
) -> Result<bool, JsError> {
    let value = get_hidden(vm, host, obj, key)?;
    if value.is_undefined() {
        return Ok(default);
    }
    Ok(to_bool(vm, value))
}

// Body helpers shared with XMLHttpRequest.

const FORM_BOUNDARY: &str = "----kitesurfFormBoundary7MA4YWxkTrZu0gW";

pub(super) fn set_header_if_missing(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    let present = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if !present {
        headers.push((name.to_owned(), value.to_owned()));
    }
}

fn is_form_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let Ok(Some(proto)) = proto_of_global(vm, host, "FormData") else {
        return false;
    };
    vm.heap.header(id).proto == Some(proto)
}

fn form_data_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Option<String>, String, Vec<u8>), JsError> {
    if let Some(id) = value.as_object()
        && let Ok(bytes_val) = get_hidden(vm, host, id, "__ks_blob_bytes")
        && bytes_val.is_object()
    {
        let data = value_to_bytes(vm, host, bytes_val)?;
        let fname = get_prop_str(vm, host, value, "name");
        let ftype = get_prop_str(vm, host, value, "type");
        let filename = if fname.is_empty() {
            "blob".to_owned()
        } else {
            fname
        };
        let content_type = if ftype.is_empty() {
            "application/octet-stream".to_owned()
        } else {
            ftype
        };
        return Ok((Some(filename), content_type, data));
    }
    let text = value_to_string(vm, host, value)?;
    Ok((None, String::new(), text.into_bytes()))
}

fn serialize_form_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<u8>, JsError> {
    let entries = get_hidden(vm, host, obj, "__ks_entries")?;
    let len = if entries.is_object() {
        array_len(vm, host, entries)
    } else {
        0
    };
    let mut out = Vec::new();
    for i in 0..len {
        let pair = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        let name_val = get_element(vm, host, pair, Value::from_i32(0))?;
        let value = get_element(vm, host, pair, Value::from_i32(1))?;
        let name = value_to_string(vm, host, name_val)?;
        let (filename, content_type, bytes) = form_data_value(vm, host, value)?;
        out.extend_from_slice(format!("--{FORM_BOUNDARY}\r\n").as_bytes());
        if let Some(filename) = filename {
            let line = format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
            );
            out.extend_from_slice(line.as_bytes());
        } else {
            let line = format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n");
            out.extend_from_slice(line.as_bytes());
        }
        out.extend_from_slice(&bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{FORM_BOUNDARY}--\r\n").as_bytes());
    Ok(out)
}

pub(super) fn body_value_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(Vec<u8>, Option<String>), JsError> {
    if let Some(id) = value.as_object() {
        if is_readable_stream(vm, host, value) {
            return Err(type_error("ReadableStream request body is not supported"));
        }
        if is_form_data(vm, host, value) {
            let bytes = serialize_form_data(vm, host, id)?;
            let ct = format!("multipart/form-data; boundary={FORM_BOUNDARY}");
            return Ok((bytes, Some(ct)));
        }
        if let Ok(bytes_val) = get_hidden(vm, host, id, "__ks_blob_bytes")
            && bytes_val.is_object()
        {
            let bytes = value_to_bytes(vm, host, bytes_val)?;
            let blob_type = get_prop_str(vm, host, value, "type");
            let content_type = if blob_type.is_empty() {
                None
            } else {
                Some(blob_type)
            };
            return Ok((bytes, content_type));
        }
        if let Ok(params) = get_hidden(vm, host, id, "__ks_params")
            && !params.is_undefined()
            && !params.is_null()
        {
            let bytes = body_to_bytes(vm, host, value)?;
            let ct = "application/x-www-form-urlencoded;charset=UTF-8".to_owned();
            return Ok((bytes, Some(ct)));
        }
        if let Some(bytes) = buffer_view_bytes(vm, host, value)? {
            return Ok((bytes, None));
        }
    }
    if value.is_string() {
        let bytes = body_to_bytes(vm, host, value)?;
        let ct = "text/plain;charset=UTF-8".to_owned();
        return Ok((bytes, Some(ct)));
    }
    Ok((body_to_bytes(vm, host, value)?, None))
}

fn add_header_if_missing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    headers: ObjectId,
    name: &str,
    value: &str,
) -> Result<ObjectId, JsError> {
    let pairs = headers_entries(vm, host, headers)?;
    if pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
        return Ok(headers);
    }
    let mut updated = pairs;
    updated.push((name.to_owned(), value.to_owned()));
    new_headers_object(vm, host, &updated)
}

fn body_bytes_with_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    headers: &mut Vec<(String, String)>,
) -> Result<Vec<u8>, JsError> {
    let (bytes, content_type) = body_value_parts(vm, host, value)?;
    if let Some(ct) = content_type {
        set_header_if_missing(headers, "content-type", &ct);
    }
    Ok(bytes)
}

// Request

pub(super) fn request_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "Request")?;
    let obj = new_object_with_proto(vm, proto);
    let input = arg(args, 0);
    let init = arg(args, 1);
    let mut method = "GET".to_owned();
    let mut url = String::new();
    let mut headers = new_headers_object(vm, host, &[])?;
    let mut body_bytes: Vec<u8> = Vec::new();
    let mut body_supplied = false;
    let mut credentials = "same-origin".to_owned();
    let mut mode = "cors".to_owned();
    let mut redirect = "follow".to_owned();
    let mut referrer = "about:client".to_owned();
    let mut referrer_policy = String::new();
    let mut cache = "default".to_owned();
    let mut integrity = String::new();
    let mut keepalive = false;
    let mut signal_val: Option<Value> = None;
    if let Some(input_id) = input.as_object() {
        let is_req = get_hidden(vm, host, input_id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            if method.is_empty() {
                method = "GET".to_owned();
            }
            url = get_prop_str(vm, host, input, "url");
            if let Ok(h) = get_prop_named(vm, host, input, "headers")
                && h.is_object()
            {
                headers = h.as_object().unwrap();
            }
            if let Ok(bytes_val) = get_hidden(vm, host, input_id, "__ks_body_bytes") {
                body_bytes = value_to_bytes(vm, host, bytes_val)?;
            }
            body_supplied = !hidden_bool(vm, host, input_id, "__ks_body_null", true)?;
            let c = get_prop_str(vm, host, input, "credentials");
            if !c.is_empty() {
                credentials = c.to_lowercase();
            }
            let m = get_prop_str(vm, host, input, "mode");
            if !m.is_empty() {
                mode = m.to_lowercase();
            }
            let r = get_prop_str(vm, host, input, "redirect");
            if !r.is_empty() {
                redirect = r.to_lowercase();
            }
            let ref_text = get_prop_str(vm, host, input, "referrer");
            if !ref_text.is_empty() {
                referrer = ref_text;
            }
            let ref_policy = get_prop_str(vm, host, input, "referrerPolicy");
            if !ref_policy.is_empty() {
                referrer_policy = ref_policy;
            }
            let c_mode = get_prop_str(vm, host, input, "cache");
            if !c_mode.is_empty() {
                cache = c_mode.to_lowercase();
            }
            let integ = get_prop_str(vm, host, input, "integrity");
            if !integ.is_empty() {
                integrity = integ;
            }
            keepalive = get_prop_bool(vm, host, input, "keepalive");
            if let Ok(sig) = get_prop_named(vm, host, input, "signal")
                && sig.is_object()
            {
                signal_val = Some(sig);
            }
        } else {
            url = value_to_string(vm, host, input)?;
        }
    } else if !input.is_undefined() && !input.is_null() {
        url = value_to_string(vm, host, input)?;
    }
    if init.is_object() {
        if let Ok(m) = get_prop_named(vm, host, init, "method")
            && !m.is_undefined()
        {
            method = value_to_string(vm, host, m)?.to_uppercase();
        }
        if let Ok(h) = get_prop_named(vm, host, init, "headers")
            && !h.is_undefined()
        {
            headers = headers_from_init(vm, host, h)?;
        }
        if let Ok(v) = get_prop_named(vm, host, init, "credentials")
            && !v.is_undefined()
        {
            credentials = value_to_string(vm, host, v)?.to_lowercase();
        }
        if let Ok(v) = get_prop_named(vm, host, init, "mode")
            && !v.is_undefined()
        {
            mode = value_to_string(vm, host, v)?.to_lowercase();
        }
        if let Ok(v) = get_prop_named(vm, host, init, "redirect")
            && !v.is_undefined()
        {
            redirect = value_to_string(vm, host, v)?.to_lowercase();
        }
        if let Ok(v) = get_prop_named(vm, host, init, "referrer")
            && !v.is_undefined()
        {
            referrer = value_to_string(vm, host, v)?;
        }
        if let Ok(v) = get_prop_named(vm, host, init, "referrerPolicy")
            && !v.is_undefined()
        {
            referrer_policy = value_to_string(vm, host, v)?;
        }
        if let Ok(v) = get_prop_named(vm, host, init, "cache")
            && !v.is_undefined()
        {
            cache = value_to_string(vm, host, v)?.to_lowercase();
        }
        if let Ok(v) = get_prop_named(vm, host, init, "integrity")
            && !v.is_undefined()
        {
            integrity = value_to_string(vm, host, v)?;
        }
        if let Ok(v) = get_prop_named(vm, host, init, "keepalive")
            && !v.is_undefined()
        {
            keepalive = to_bool(vm, v);
        }
        if let Ok(sig) = get_prop_named(vm, host, init, "signal") {
            if sig.is_null() {
                signal_val = None;
            } else if sig.is_object() {
                signal_val = Some(sig);
            }
        }
        if let Ok(b) = get_prop_named(vm, host, init, "body")
            && !b.is_nullish()
        {
            let (bytes, content_type) = body_value_parts(vm, host, b)?;
            body_bytes = bytes;
            body_supplied = true;
            if let Some(ct) = content_type {
                headers = add_header_if_missing(vm, host, headers, "content-type", &ct)?;
            }
        }
    }
    if (method == "GET" || method == "HEAD") && body_supplied {
        return Err(type_error("Request with GET/HEAD method cannot have body"));
    }
    let headers = filter_request_headers(vm, host, headers)?;
    if mode == "no-cors" {
        define_hidden(vm, host, headers, "__ks_no_cors_guard", Value::TRUE);
    }
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or(url.clone())
    });
    define_str_prop(vm, host, obj, "method", &method);
    define_str_prop(vm, host, obj, "url", &resolved);
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_str_prop(vm, host, obj, "mode", &mode);
    define_str_prop(vm, host, obj, "credentials", &credentials);
    define_str_prop(vm, host, obj, "cache", &cache);
    define_str_prop(vm, host, obj, "redirect", &redirect);
    define_str_prop(vm, host, obj, "referrer", &referrer);
    define_str_prop(vm, host, obj, "referrerPolicy", &referrer_policy);
    define_str_prop(vm, host, obj, "integrity", &integrity);
    define_str_prop(vm, host, obj, "destination", "");
    define_prop(vm, host, obj, "keepalive", bool_val(keepalive));
    let signal = match signal_val {
        Some(sig) => sig,
        None => Value::from_object(new_abort_signal(vm, host)?),
    };
    define_prop(vm, host, obj, "signal", signal);
    define_hidden(vm, host, obj, "__ks_req", Value::TRUE);
    define_hidden_str(vm, host, obj, "__ks_url", &resolved);
    let body_arr = bytes_to_uint8_array(vm, host, &body_bytes);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    define_hidden(vm, host, obj, "__ks_body_null", bool_val(!body_supplied));
    define_hidden(vm, host, obj, "__ks_body_used", Value::FALSE);
    Ok(Value::from_object(obj))
}

pub(super) fn request_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    value_to_bytes(vm, host, value)
}

fn request_used_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Option<Value>, JsError> {
    let obj = this_obj(this)?;
    if hidden_bool(vm, host, obj, "__ks_body_used", false)? {
        return Ok(Some(type_error_value(
            vm,
            host,
            "Body has already been consumed",
        )?));
    }
    if !hidden_bool(vm, host, obj, "__ks_body_null", true)? {
        define_hidden(vm, host, obj, "__ks_body_used", Value::TRUE);
    }
    Ok(None)
}

pub(super) fn request_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let text = decode_utf8_text(&bytes);
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

pub(super) fn request_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let text = decode_utf8_text(&bytes);
    match json_parse(vm, host, &text) {
        Ok(value) => promise_resolve(vm, host, value),
        Err(_) => {
            let __r = str_value(vm, "SyntaxError");
            promise_reject(vm, host, __r)
        }
    }
}

pub(super) fn request_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let view = bytes_to_uint8_array(vm, host, &bytes);
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

pub(super) fn request_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let view = bytes_to_uint8_array(vm, host, &bytes);
    promise_resolve(vm, host, view)
}

pub(super) fn request_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let content_type = headers_content_type(vm, host, this)?;
    let blob = new_blob_object(vm, host, &bytes, &content_type)?;
    promise_resolve(vm, host, Value::from_object(blob))
}

pub(super) fn request_formdata(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(reason) = request_used_error(vm, host, this)? {
        return promise_reject(vm, host, reason);
    }
    let bytes = request_body_bytes(vm, host, this)?;
    let content_type = headers_content_type(vm, host, this)?;
    formdata_promise(vm, host, &bytes, &content_type)
}

pub(super) fn request_body_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if hidden_bool(vm, host, obj, "__ks_body_null", true)? {
        return Ok(Value::NULL);
    }
    body_stream_value(vm, host, obj)
}

pub(super) fn request_body_used_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let used = hidden_bool(vm, host, obj, "__ks_body_used", false)?;
    Ok(bool_val(used))
}

pub(super) fn request_clone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Request");
    vm.construct_value_with_target(host, ctor, &[this], ctor)
}

pub(super) fn install_request(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.request = Some(proto));
    let ctor = install_ctor(vm, host, "Request", proto, request_ctor);
    define_str_prop(vm, host, ctor, "name", "Request");
    install_method(vm, host, proto, "text", request_text);
    install_method(vm, host, proto, "json", request_json);
    install_method(vm, host, proto, "arrayBuffer", request_array_buffer);
    install_method(vm, host, proto, "blob", request_blob);
    install_method(vm, host, proto, "bytes", request_bytes);
    install_method(vm, host, proto, "formData", request_formdata);
    install_method(vm, host, proto, "clone", request_clone);
    install_accessor(vm, host, proto, "body", Some(request_body_get), None);
    install_accessor(
        vm,
        host,
        proto,
        "bodyUsed",
        Some(request_body_used_get),
        None,
    );
}

// Response

pub(super) fn status_text_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn new_response_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    meta: &ResponseMeta,
    header_pairs: &[(String, String)],
    body: &[u8],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Response")?;
    let obj = new_object_with_proto(vm, proto);
    let headers = new_headers_object(vm, host, header_pairs)?;
    define_prop(
        vm,
        host,
        obj,
        "status",
        Value::from_u32(u32::from(meta.status)),
    );
    define_str_prop(vm, host, obj, "statusText", meta.status_text);
    define_prop(
        vm,
        host,
        obj,
        "ok",
        bool_val((200..300).contains(&meta.status)),
    );
    define_str_prop(vm, host, obj, "url", meta.url);
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_prop(vm, host, obj, "redirected", Value::FALSE);
    define_str_prop(vm, host, obj, "type", meta.response_type);
    define_prop(vm, host, obj, "bodyUsed", Value::FALSE);
    let body_arr = bytes_to_uint8_array(vm, host, body);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    let null_body = meta.null_body
        || is_null_body_status(meta.status)
        || meta.status == 0
        || meta.response_type == "opaque";
    define_hidden(vm, host, obj, "__ks_body_null", bool_val(null_body));
    Ok(obj)
}

fn is_readable_stream(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let check = crate::state::hooks_get(vm, host, "isReadableStream");
    if !is_callable(vm, check) {
        return false;
    }
    vm.call_value(check, Value::UNDEFINED, &[value], host)
        .map(|v| to_bool(vm, v))
        .unwrap_or(false)
}

pub(super) fn drain_stream_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Vec<u8>>, JsError> {
    if !value.is_object() || !is_readable_stream(vm, host, value) {
        return Ok(None);
    }
    let drain = crate::state::hooks_get(vm, host, "drainStream");
    if !is_callable(vm, drain) {
        return Err(type_error("ReadableStream body is not supported"));
    }
    let bytes = vm.call_value(drain, Value::UNDEFINED, &[value], host)?;
    Ok(Some(value_to_bytes(vm, host, bytes)?))
}

pub(super) fn response_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let body = arg(args, 0);
    let init = arg(args, 1);
    let status = if init.is_object() {
        match get_prop_named(vm, host, init, "status") {
            Ok(v) if !v.is_undefined() => value_to_number(vm, host, v).unwrap_or(200.0) as u16,
            _ => 200,
        }
    } else {
        200
    };
    let status_text = if init.is_object() {
        get_prop_str(vm, host, init, "statusText")
    } else {
        String::new()
    };
    let mut headers = if init.is_object() {
        match get_prop_named(vm, host, init, "headers") {
            Ok(h) if !h.is_undefined() => headers_from_init(vm, host, h)?,
            _ => new_headers_object(vm, host, &[])?,
        }
    } else {
        new_headers_object(vm, host, &[])?
    };
    let null_status = is_null_body_status(status);
    if null_status && !body.is_nullish() {
        return Err(type_error(
            "Response with null body status cannot have body",
        ));
    }
    let mut bytes = Vec::new();
    if !body.is_nullish() {
        if let Some(stream_bytes) = drain_stream_body(vm, host, body)? {
            bytes = stream_bytes;
        } else {
            let (parsed, content_type) = body_value_parts(vm, host, body)?;
            bytes = parsed;
            if let Some(ct) = content_type {
                headers = add_header_if_missing(vm, host, headers, "content-type", &ct)?;
            }
        }
    }
    let header_pairs = headers_entries(vm, host, headers)?;
    let meta = ResponseMeta {
        url: "",
        status,
        status_text: &status_text,
        response_type: "default",
        null_body: body.is_nullish() || null_status,
    };
    let obj = new_response_object(vm, host, &meta, &header_pairs, &bytes)?;
    Ok(Value::from_object(obj))
}

pub(super) fn response_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    value_to_bytes(vm, host, value)
}

fn body_stream_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden(vm, host, obj, "__ks_body_stream")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let mut bytes = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    if !bytes.is_object() {
        bytes = bytes_to_uint8_array(vm, host, &[]);
    }
    let mut maker = crate::state::hooks_get(vm, host, "makeByteStream");
    if !is_callable(vm, maker) {
        super::streams::ensure_streams_installed(vm, host)?;
        maker = crate::state::hooks_get(vm, host, "makeByteStream");
    }
    if !is_callable(vm, maker) {
        return Ok(Value::NULL);
    }
    let stream = vm.call_value(maker, Value::UNDEFINED, &[bytes], host)?;
    if !stream.is_object() {
        return Ok(Value::NULL);
    }
    define_hidden(vm, host, obj, "__ks_body_stream", stream);
    Ok(stream)
}

pub(super) fn response_body_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let hidden = get_hidden(vm, host, obj, "__ks_body_null")?;
    let is_null = if hidden.is_undefined() {
        let status = get_prop_named(vm, host, this, "status")
            .ok()
            .and_then(|v| value_to_number(vm, host, v).ok())
            .unwrap_or(0.0) as u16;
        is_null_body_status(status) || status == 0
    } else {
        to_bool(vm, hidden)
    };
    if is_null {
        return Ok(Value::NULL);
    }
    body_stream_value(vm, host, obj)
}

pub(super) fn response_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let text = decode_utf8_text(&bytes);
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

pub(super) fn response_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let text = decode_utf8_text(&bytes);
    match json_parse(vm, host, &text) {
        Ok(value) => promise_resolve(vm, host, value),
        Err(_) => {
            let __r = str_value(vm, "SyntaxError");
            promise_reject(vm, host, __r)
        }
    }
}

pub(super) fn response_array_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let view = bytes_to_uint8_array(vm, host, &bytes);
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

pub(super) fn response_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let content_type = headers_content_type(vm, host, this)?;
    let blob = new_blob_object(vm, host, &bytes, &content_type)?;
    promise_resolve(vm, host, Value::from_object(blob))
}

pub(super) fn response_clone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let bytes = response_body_bytes(vm, host, this)?;
    let url = get_prop_str(vm, host, this, "url");
    let status = {
        let __v = get_prop_named(vm, host, this, "status")?;
        value_to_number(vm, host, __v)
    }
    .unwrap_or(200.0) as u16;
    let status_text = get_prop_str(vm, host, this, "statusText");
    let response_type = get_prop_str(vm, host, this, "type");
    let header_pairs = match get_prop_named(vm, host, this, "headers") {
        Ok(h) if h.is_object() => headers_entries(vm, host, h.as_object().unwrap())?,
        _ => Vec::new(),
    };
    let null_body = hidden_bool(vm, host, obj, "__ks_body_null", is_null_body_status(status))?;
    let meta = ResponseMeta {
        url: &url,
        status,
        status_text: &status_text,
        response_type: &response_type,
        null_body,
    };
    let clone = new_response_object(vm, host, &meta, &header_pairs, &bytes)?;
    Ok(Value::from_object(clone))
}

pub(super) fn response_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let view = bytes_to_uint8_array(vm, host, &bytes);
    promise_resolve(vm, host, view)
}

pub(super) fn response_static_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = arg(args, 0);
    let init = arg(args, 1);
    let text = match json_stringify(vm, host, data) {
        Some(text) => text,
        None => value_to_string(vm, host, data)?,
    };
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    if init.is_object()
        && let Ok(h) = get_prop_named(vm, host, init, "headers")
        && !h.is_undefined()
    {
        let headers_obj = headers_from_init(vm, host, h)?;
        for pair in headers_entries(vm, host, headers_obj)? {
            if pair.0 != "content-type" {
                headers.push(pair);
            }
        }
    }
    let status = if init.is_object() {
        match get_prop_named(vm, host, init, "status") {
            Ok(v) if !v.is_undefined() => value_to_number(vm, host, v).unwrap_or(200.0) as u16,
            _ => 200,
        }
    } else {
        200
    };
    let status_text = if init.is_object() {
        get_prop_str(vm, host, init, "statusText")
    } else {
        String::new()
    };
    let meta = ResponseMeta {
        url: "",
        status,
        status_text: &status_text,
        response_type: "default",
        null_body: false,
    };
    let obj = new_response_object(vm, host, &meta, &headers, text.as_bytes())?;
    Ok(Value::from_object(obj))
}

pub(super) fn response_static_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let meta = ResponseMeta {
        url: "",
        status: 0,
        status_text: "",
        response_type: "error",
        null_body: true,
    };
    let obj = new_response_object(vm, host, &meta, &[], &[])?;
    Ok(Value::from_object(obj))
}

pub(super) fn response_static_redirect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = arg_string(vm, host, args, 0)?;
    let status = if arg(args, 1).is_undefined() {
        302u16
    } else {
        value_to_number(vm, host, arg(args, 1)).unwrap_or(302.0) as u16
    };
    let headers = vec![("location".to_owned(), url.clone())];
    let meta = ResponseMeta {
        url: &url,
        status,
        status_text: status_text_for(status),
        response_type: "default",
        null_body: true,
    };
    let obj = new_response_object(vm, host, &meta, &headers, &[])?;
    Ok(Value::from_object(obj))
}

struct MultipartPart {
    name: String,
    filename: Option<String>,
    content_type: String,
    body: Vec<u8>,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_type_param(content_type: &str, key: &str) -> Option<String> {
    for segment in content_type.split(';').skip(1) {
        let Some((name, value)) = segment.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(key) {
            let value = value.trim();
            let unquoted = value
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .unwrap_or(value);
            return Some(unquoted.replace("\\\"", "\""));
        }
    }
    None
}

fn disposition_param(value: &str, key: &str) -> Option<String> {
    for segment in value.split(';') {
        let Some((name, raw)) = segment.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case(key) {
            continue;
        }
        let raw = raw.trim();
        let text = raw
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .unwrap_or(raw);
        return Some(text.replace("\\\"", "\""));
    }
    None
}

fn parse_multipart_part(part: &[u8]) -> Option<MultipartPart> {
    let (header_end, sep_len) = find_subslice(part, b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| find_subslice(part, b"\n\n").map(|i| (i, 2)))?;
    let headers = String::from_utf8_lossy(&part[..header_end]);
    let body = part[header_end + sep_len..].to_vec();
    let mut name = None;
    let mut filename = None;
    let mut content_type = String::new();
    for line in headers.split(['\r', '\n']).filter(|line| !line.is_empty()) {
        let Some((raw_name, raw_value)) = line.split_once(':') else {
            continue;
        };
        let header_name = raw_name.trim().to_ascii_lowercase();
        let value = raw_value.trim();
        if header_name == "content-disposition" {
            name = disposition_param(value, "name");
            filename = disposition_param(value, "filename");
        } else if header_name == "content-type" {
            content_type = value.to_ascii_lowercase();
        }
    }
    let name = name?;
    Some(MultipartPart {
        name,
        filename,
        content_type,
        body,
    })
}

fn parse_multipart_parts(body: &[u8], boundary: &str) -> Vec<MultipartPart> {
    let mut parts = Vec::new();
    if boundary.is_empty() {
        return parts;
    }
    let delimiter = format!("--{boundary}").into_bytes();
    let mut marker = b"\r\n".to_vec();
    marker.extend_from_slice(&delimiter);
    let Some(first) = find_subslice(body, &delimiter) else {
        return parts;
    };
    let mut pos = first + delimiter.len();
    loop {
        if pos >= body.len() {
            break;
        }
        let rest = &body[pos..];
        if rest.starts_with(b"--") {
            break;
        }
        if rest.starts_with(b"\r\n") {
            pos += 2;
        } else if rest.starts_with(b"\n") {
            pos += 1;
        } else {
            break;
        }
        let Some(rel) = find_subslice(&body[pos..], &marker) else {
            break;
        };
        if let Some(part) = parse_multipart_part(&body[pos..pos + rel]) {
            parts.push(part);
        }
        pos += rel + marker.len();
    }
    parts
}

fn new_form_file(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    content_type: &str,
    body: &[u8],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "File")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "name", name);
    define_prop(vm, host, obj, "lastModified", Value::from_number(0.0));
    define_str_prop(vm, host, obj, "type", &content_type.to_ascii_lowercase());
    define_prop(vm, host, obj, "size", Value::from_u32(body.len() as u32));
    let data = bytes_to_uint8_array(vm, host, body);
    define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    Ok(Value::from_object(obj))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn urlencoded_entries(vm: &mut Vm, body: &[u8]) -> Vec<(String, Value)> {
    let text = String::from_utf8_lossy(body);
    let mut entries = Vec::new();
    for pair in text.split('&').filter(|pair| !pair.is_empty()) {
        let (raw_name, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = percent_decode(raw_name);
        let value = str_value(vm, &percent_decode(raw_value));
        entries.push((name, value));
    }
    entries
}

fn multipart_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    body: &[u8],
    boundary: &str,
) -> Result<Vec<(String, Value)>, JsError> {
    let mut entries = Vec::new();
    for part in parse_multipart_parts(body, boundary) {
        let value = match part.filename {
            Some(filename) => new_form_file(vm, host, &filename, &part.content_type, &part.body)?,
            None => {
                let text = String::from_utf8_lossy(&part.body);
                str_value(vm, &text)
            }
        };
        entries.push((part.name, value));
    }
    Ok(entries)
}

fn formdata_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
    content_type: &str,
) -> Result<Value, JsError> {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let entries = if essence == "multipart/form-data" {
        let boundary = content_type_param(content_type, "boundary").unwrap_or_default();
        multipart_entries(vm, host, bytes, &boundary)?
    } else if essence == "application/x-www-form-urlencoded" {
        urlencoded_entries(vm, bytes)
    } else {
        let reason = type_error_value(vm, host, "Unsupported content type for formData()")?;
        return promise_reject(vm, host, reason);
    };
    let proto = proto_of_global(vm, host, "FormData")?;
    let form = new_object_with_proto(vm, proto);
    super::form_data::form_store(vm, host, form, &entries)?;
    promise_resolve(vm, host, Value::from_object(form))
}

pub(super) fn response_formdata(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let content_type = headers_content_type(vm, host, this)?;
    formdata_promise(vm, host, &bytes, &content_type)
}

const FETCH_HELPERS_JS: &str = r#"(function(g, ks){
var slotGet=ks.slotGet, slotSet=ks.slotSet, slotHas=ks.slotHas, slotDelete=ks.slotDelete;
var applyFn=g.Reflect.apply, PromiseCtor=g.Promise;
var promiseThen=PromiseCtor.prototype.then, promiseResolve=PromiseCtor.resolve, promiseReject=PromiseCtor.reject;
var defineProperty=g.Object.defineProperty;
var streamDrains={
  get:function(o){return slotGet(o,"__ks_streamDrain");},
  set:function(o,v){slotSet(o,"__ks_streamDrain",v);},
  has:function(o){return slotHas(o,"__ks_streamDrain");}
};
function ReadableStream(source){
if(!(this instanceof ReadableStream)){throw new TypeError("Failed to construct 'ReadableStream'");}
var src=source||{};var queue=[];var closed=false;var errored=false;var errorValue;
var locked=false;var self=this;
var controller={enqueue:function(c){if(!closed&&!errored){queue.push(c);}},
close:function(){closed=true;},error:function(e){errored=true;errorValue=e;},desiredSize:1};
try{if(typeof src.start==="function"){src.start(controller);}}catch(e){errored=true;errorValue=e;}
function readOnce(){return new PromiseCtor(function(resolve,reject){
if(errored){reject(errorValue);return;}
if(queue.length>0){resolve({value:queue.shift(),done:false});return;}
if(!closed&&typeof src.pull==="function"){
try{src.pull(controller);}catch(e){errored=true;errorValue=e;}
if(errored){reject(errorValue);return;}
if(queue.length>0){resolve({value:queue.shift(),done:false});return;}}
resolve({value:undefined,done:true});});}
self.getReader=function(){if(locked){throw new TypeError("ReadableStream is locked");}
locked=true;return{read:function(){return readOnce();},
releaseLock:function(){locked=false;},cancel:function(reason){locked=false;return self.cancel(reason);}};};
self.cancel=function(reason){if(locked){return applyFn(promiseReject,PromiseCtor,[new TypeError("ReadableStream is locked")]);}
closed=true;queue.length=0;
if(typeof src.cancel==="function"){try{return applyFn(promiseResolve,PromiseCtor,[src.cancel(reason)]);}catch(e){return applyFn(promiseReject,PromiseCtor,[e]);}}
return applyFn(promiseResolve,PromiseCtor,[undefined]);};
function appendChunk(out,chunk){
if(chunk&&typeof chunk.byteLength==="number"&&chunk.buffer){
var v=new Uint8Array(chunk.buffer,chunk.byteOffset||0,chunk.byteLength);
for(var i=0;i<v.length;i++){out.push(v[i]);}
return;}
if(chunk instanceof ArrayBuffer){var a=new Uint8Array(chunk);
for(var j=0;j<a.length;j++){out.push(a[j]);}return;}
throw new TypeError("Chunk is not a Uint8Array");}
var drainBytes=function(){
if(locked){throw new TypeError("ReadableStream is locked");}
locked=true;var out=[];var guard=0;
try{
while(!closed&&!errored&&guard<65536){
if(queue.length>0){appendChunk(out,queue.shift());continue;}
if(typeof src.pull!=="function"){break;}
try{src.pull(controller);}catch(e){errored=true;errorValue=e;break;}
guard+=1;
if(queue.length===0&&!closed&&!errored){break;}}
if(errored){throw errorValue;}
while(queue.length>0){appendChunk(out,queue.shift());}
}finally{locked=false;}
return out;};
streamDrains.set(self,drainBytes);
self.tee=function(){if(locked){throw new TypeError("ReadableStream is locked");}
var chunks=[];var guard=0;
while(!closed&&!errored&&guard<65536){
if(queue.length>0){chunks.push(queue.shift());continue;}
if(typeof src.pull!=="function"){break;}
try{src.pull(controller);}catch(e){errored=true;errorValue=e;}
guard+=1;
if(queue.length===0&&!closed&&!errored){break;}}
while(queue.length>0){chunks.push(queue.shift());}
var failed=errored;var failure=errorValue;locked=true;
function branch(){return new ReadableStream({start:function(c){
for(var i=0;i<chunks.length;i++){c.enqueue(chunks[i]);}
if(failed){c.error(failure);}else{c.close();}}});}
return [branch(),branch()];};
self.pipeTo=function(dest){
var reader=self.getReader();
var writer=dest&&typeof dest.getWriter==="function"?dest.getWriter():null;
function pump(){return applyFn(promiseThen,reader.read(),[function(r){
if(r.done){return writer?applyFn(promiseResolve,PromiseCtor,[writer.close()]):undefined;}
if(!writer){return pump();}
return applyFn(promiseThen,applyFn(promiseResolve,PromiseCtor,[writer.write(r.value)]),[pump]);}]);}
return pump();};
defineProperty(self,"locked",{get:function(){return locked;}});
}
g.ReadableStream=ReadableStream;
ks.isReadableStream=function(v){return streamDrains.has(v);};
ks.drainStream=function(v){var d=streamDrains.get(v);return d?d():undefined;};
ks.makeByteStream=function(bytes){
var data=new Uint8Array(bytes);
return new ReadableStream({start:function(c){
if(data.length===0){c.close();return;}
var size=data.length>1?Math.ceil(data.length/2):data.length;
for(var i=0;i<data.length;i+=size){c.enqueue(data.slice(i,i+size));}
c.close();}});};
ks.fetchThen=function(finish,promise,type,url,credentials,method){
return applyFn(promiseThen,promise,[function(response){return finish(response,type,url,credentials,method);}]);};
})"#;

fn finalize_opaque_response(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    define_prop(vm, host, obj, "status", Value::from_u32(0));
    define_str_prop(vm, host, obj, "statusText", "");
    define_prop(vm, host, obj, "ok", Value::FALSE);
    define_str_prop(vm, host, obj, "url", "");
    let headers = new_headers_object(vm, host, &[])?;
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_prop(vm, host, obj, "redirected", Value::FALSE);
    let empty = bytes_to_uint8_array(vm, host, &[]);
    define_hidden(vm, host, obj, "__ks_body_bytes", empty);
    define_hidden(vm, host, obj, "__ks_body_null", Value::TRUE);
    Ok(Value::from_object(obj))
}

fn fetch_finalize_response(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let response = arg(args, 0);
    let Some(obj) = response.as_object() else {
        return Ok(response);
    };
    let response_type = arg_string(vm, host, args, 1)?;
    let fallback_url = arg_string(vm, host, args, 2)?;
    let method = arg_string(vm, host, args, 4)?;
    let existing_url = get_prop_str(vm, host, response, "url");
    let url = if existing_url.is_empty() {
        fallback_url
    } else {
        clean_url(&existing_url).to_owned()
    };
    define_str_prop(vm, host, obj, "url", &url);
    define_str_prop(vm, host, obj, "type", &response_type);
    if response_type == "opaque" {
        return finalize_opaque_response(vm, host, obj);
    }
    let status = get_prop_named(vm, host, response, "status")
        .ok()
        .and_then(|v| value_to_number(vm, host, v).ok())
        .unwrap_or(0.0) as u16;
    let null_body = method == "HEAD" || is_null_body_status(status);
    define_hidden(vm, host, obj, "__ks_body_null", bool_val(null_body));
    if null_body {
        let empty = bytes_to_uint8_array(vm, host, &[]);
        define_hidden(vm, host, obj, "__ks_body_bytes", empty);
    }
    Ok(response)
}

pub(super) fn install_response(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.response = Some(proto));
    let ctor = install_ctor(vm, host, "Response", proto, response_ctor);
    define_str_prop(vm, host, ctor, "name", "Response");
    install_method(vm, host, proto, "text", response_text);
    install_method(vm, host, proto, "json", response_json);
    install_method(vm, host, proto, "arrayBuffer", response_array_buffer);
    install_method(vm, host, proto, "blob", response_blob);
    install_method(vm, host, proto, "formData", response_formdata);
    install_method(vm, host, proto, "clone", response_clone);
    install_method(vm, host, proto, "bytes", response_bytes);
    install_method(vm, host, ctor, "json", response_static_json);
    install_method(vm, host, ctor, "error", response_static_error);
    install_method(vm, host, ctor, "redirect", response_static_redirect);
    install_accessor(vm, host, proto, "body", Some(response_body_get), None);
    let finalize_atom = vm.intern("fetchFinalize");
    let finalize = vm.register_native(finalize_atom, fetch_finalize_response);
    crate::state::hooks_set(vm, host, "fetchFinalize", finalize);
    let hooks = crate::state::hooks_object(vm);
    let global = Value::from_object(global_object_id(vm));
    if let Ok(func) = vm.eval_source(FETCH_HELPERS_JS, host) {
        let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], host);
    }
}

const PENDING_PROMISE_JS: &str = "(function(){var resolve, reject; var promise = new Promise(function(res, rej){ resolve = res; reject = rej; }); return [promise, resolve, reject];})()";

fn fetch_request_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: Value,
    init: Value,
) -> Result<Vec<(String, String)>, JsError> {
    let mut headers = Vec::new();
    if let Some(input_id) = input.as_object() {
        let is_req = get_hidden(vm, host, input_id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req
            && let Ok(h) = get_prop_named(vm, host, input, "headers")
            && let Some(hid) = h.as_object()
        {
            headers = headers_entries(vm, host, hid)?;
        }
    }
    if init.is_object()
        && let Ok(h) = get_prop_named(vm, host, init, "headers")
        && !h.is_undefined()
    {
        let headers_obj = headers_from_init(vm, host, h)?;
        headers = headers_entries(vm, host, headers_obj)?;
    }
    headers.retain(|(name, value)| !is_forbidden_request_header(name, value));
    Ok(headers)
}

fn fetch_request_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: Value,
    init: Value,
    headers: &mut Vec<(String, String)>,
) -> Result<Vec<u8>, JsError> {
    let mut body = Vec::new();
    if let Some(input_id) = input.as_object() {
        let is_req = get_hidden(vm, host, input_id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req && let Ok(bytes_val) = get_hidden(vm, host, input_id, "__ks_body_bytes") {
            body = value_to_bytes(vm, host, bytes_val)?;
        }
    }
    if init.is_object()
        && let Ok(b) = get_prop_named(vm, host, init, "body")
        && !b.is_nullish()
    {
        body = body_bytes_with_headers(vm, host, b, headers)?;
    }
    Ok(body)
}

fn start_async_fetch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: &str,
    resolved: &str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> Result<Value, JsError> {
    let triple = vm.eval_source(PENDING_PROMISE_JS, host)?;
    vm.with_rooted([triple], |vm| {
        let promise = get_element(vm, &mut *host, triple, Value::from_i32(0))?;
        let resolve_fn = get_element(vm, &mut *host, triple, Value::from_i32(1))?;
        let reject_fn = get_element(vm, &mut *host, triple, Value::from_i32(2))?;
        with_state_mut(|s| {
            s.next_fetch_id = s.next_fetch_id.wrapping_add(1).max(1);
            let id = s.next_fetch_id;
            s.pending_fetches.push(PendingFetch {
                id,
                url: resolved.to_owned(),
                method: method.to_owned(),
                headers,
                body,
                resolve_fn,
                reject_fn,
                emitted: false,
            });
        });
        Ok(promise)
    })
}

fn fetch_init_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: Value,
    name: &str,
) -> Option<String> {
    let value = get_prop_named(vm, host, init, name).ok()?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    value_to_string(vm, host, value).ok()
}

fn percent_decode_data_url(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn is_http_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | b' ')
}

fn trim_http_whitespace(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_ascii() && is_http_whitespace(c as u8))
}

fn trim_http_trailing(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_ascii() && is_http_whitespace(c as u8))
}

fn is_http_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn parse_quoted_mime_value(rest: &str) -> String {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if c == '"' {
            break;
        }
        out.push(c);
    }
    out
}

fn skip_mime_parameter(input: &str, mut pos: usize) -> usize {
    while pos < input.len() && input.as_bytes()[pos] != b';' {
        pos += 1;
    }
    pos
}

fn serialize_mime_value(value: &str) -> String {
    let is_token = !value.is_empty() && value.bytes().all(is_http_token_char);
    if is_token {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn parse_mime_type(input: &str) -> Option<String> {
    let text = trim_http_whitespace(input);
    let bytes = text.as_bytes();
    let slash = text.find('/')?;
    let type_part = &text[..slash];
    if type_part.is_empty() || !type_part.bytes().all(is_http_token_char) {
        return None;
    }
    let after = &text[slash + 1..];
    let semi = after.find(';');
    let subtype_raw = match semi {
        Some(index) => &after[..index],
        None => after,
    };
    let subtype = trim_http_trailing(subtype_raw);
    if subtype.is_empty() || !subtype.bytes().all(is_http_token_char) {
        return None;
    }
    let mut out = format!(
        "{}/{}",
        type_part.to_ascii_lowercase(),
        subtype.to_ascii_lowercase()
    );
    let mut params: Vec<(String, String)> = Vec::new();
    let mut pos = match semi {
        Some(index) => slash + 1 + index,
        None => bytes.len(),
    };
    while pos < bytes.len() {
        pos += 1;
        while pos < bytes.len() && is_http_whitespace(bytes[pos]) {
            pos += 1;
        }
        let name_start = pos;
        while pos < bytes.len() {
            let byte = bytes[pos];
            if byte == b'=' || byte == b';' || is_http_whitespace(byte) {
                break;
            }
            pos += 1;
        }
        let name = &text[name_start..pos];
        if name.is_empty() || !name.bytes().all(is_http_token_char) {
            pos = skip_mime_parameter(text, pos);
            continue;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            pos = skip_mime_parameter(text, pos);
            continue;
        }
        pos += 1;
        let value_start = pos;
        while pos < bytes.len() && bytes[pos] != b';' {
            pos += 1;
        }
        let raw_value = trim_http_trailing(&text[value_start..pos]);
        if raw_value.is_empty() {
            continue;
        }
        let value = if let Some(quoted) = raw_value.strip_prefix('"') {
            parse_quoted_mime_value(quoted)
        } else {
            raw_value.to_owned()
        };
        let lower_name = name.to_ascii_lowercase();
        if !params.iter().any(|(existing, _)| existing == &lower_name) {
            params.push((lower_name, value));
        }
    }
    for (name, value) in params {
        out.push(';');
        out.push_str(&name);
        out.push('=');
        out.push_str(&serialize_mime_value(&value));
    }
    Some(out)
}

fn parse_data_url_mime(meta: &str) -> (String, bool) {
    let trimmed = trim_http_whitespace(meta);
    let mut base64 = false;
    let mut mime_raw = trimmed;
    if let Some(pos) = trimmed.rfind(';') {
        let suffix = trim_http_whitespace(&trimmed[pos + 1..]);
        if suffix.eq_ignore_ascii_case("base64") {
            base64 = true;
            mime_raw = &trimmed[..pos];
        }
    }
    let mut mime = trim_http_whitespace(mime_raw).to_owned();
    if mime.starts_with(';') {
        mime = format!("text/plain{mime}");
    }
    let parsed = parse_mime_type(&mime).unwrap_or_else(|| "text/plain;charset=US-ASCII".to_owned());
    (parsed, base64)
}

pub(super) fn data_url_response(resolved: &str) -> Option<(String, Vec<u8>)> {
    let url = clean_url(resolved);
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let (mime, base64) = parse_data_url_mime(meta);
    let decoded = percent_decode_data_url(payload);
    let body = if base64 {
        let text = String::from_utf8_lossy(&decoded);
        base64_decode(&text)?
    } else {
        decoded
    };
    Some((mime, body))
}

fn fetch_blob_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: &str,
    resolved: &str,
) -> Result<Value, JsError> {
    if method != "GET" {
        let reason = type_error_value(vm, host, "Blob URL fetch requires GET")?;
        return promise_reject(vm, host, reason);
    }
    let Some((content_type, bytes)) = blob_url_lookup(resolved) else {
        let reason = type_error_value(vm, host, "Failed to fetch blob URL")?;
        return promise_reject(vm, host, reason);
    };
    let headers = vec![
        ("content-type".to_owned(), content_type),
        ("content-length".to_owned(), bytes.len().to_string()),
    ];
    let url = clean_url(resolved);
    let meta = ResponseMeta {
        url,
        status: 200,
        status_text: "OK",
        response_type: "basic",
        null_body: false,
    };
    let obj = new_response_object(vm, host, &meta, &headers, &bytes)?;
    promise_resolve(vm, host, Value::from_object(obj))
}

fn wrap_async_fetch_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    promise: Value,
    response_type: &str,
    url: &str,
    credentials_include: bool,
    method: &str,
) -> Result<Value, JsError> {
    let helper = crate::state::hooks_get(vm, host, "fetchThen");
    let finalize = crate::state::hooks_get(vm, host, "fetchFinalize");
    if !is_callable(vm, helper) || !is_callable(vm, finalize) {
        return Ok(promise);
    }
    let args = [
        finalize,
        promise,
        str_value(vm, response_type),
        str_value(vm, url),
        bool_val(credentials_include),
        str_value(vm, method),
    ];
    vm.call_value(helper, Value::UNDEFINED, &args, host)
}

pub(super) fn fetch_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg(args, 0);
    let init = arg(args, 1);
    let mut method = "GET".to_owned();
    let mut raw_url = String::new();
    let mut credentials = "same-origin".to_owned();
    let mut mode = "cors".to_owned();
    let mut redirect = "follow".to_owned();
    let mut referrer = String::new();
    let mut referrer_policy = String::new();
    let mut referrer_given = false;
    let mut input_has_body = false;
    if let Some(id) = input.as_object() {
        let is_req = get_hidden(vm, host, id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            raw_url = get_prop_str(vm, host, input, "url");
            input_has_body = !hidden_bool(vm, host, id, "__ks_body_null", true)?;
            if input_has_body {
                define_hidden(vm, host, id, "__ks_body_used", Value::TRUE);
            }
            let c = get_prop_str(vm, host, input, "credentials");
            if !c.is_empty() {
                credentials = c.to_lowercase();
            }
            let m = get_prop_str(vm, host, input, "mode");
            if !m.is_empty() {
                mode = m.to_lowercase();
            }
            let r = get_prop_str(vm, host, input, "redirect");
            if !r.is_empty() {
                redirect = r.to_lowercase();
            }
            referrer = get_prop_str(vm, host, input, "referrer");
            referrer_given = !referrer.is_empty();
            let rp = get_prop_str(vm, host, input, "referrerPolicy");
            if !rp.is_empty() {
                referrer_policy = rp;
            }
        } else {
            raw_url = value_to_string(vm, host, input)?;
        }
    } else if !input.is_undefined() && !input.is_null() {
        raw_url = value_to_string(vm, host, input)?;
    }
    if init.is_object() {
        if let Ok(m) = get_prop_named(vm, host, init, "method")
            && !m.is_undefined()
        {
            method = value_to_string(vm, host, m)?.to_uppercase();
        }
        if let Some(v) = fetch_init_string(vm, host, init, "credentials") {
            credentials = v.to_lowercase();
        }
        if let Some(v) = fetch_init_string(vm, host, init, "mode") {
            mode = v.to_lowercase();
        }
        if let Some(v) = fetch_init_string(vm, host, init, "redirect") {
            redirect = v.to_lowercase();
        }
        if let Some(v) = fetch_init_string(vm, host, init, "referrer") {
            referrer = v;
            referrer_given = true;
        }
        if let Some(v) = fetch_init_string(vm, host, init, "referrerPolicy") {
            referrer_policy = v;
        }
        if let Ok(signal) = get_prop_named(vm, host, init, "signal")
            && signal.is_object()
            && get_prop_bool(vm, host, signal, "aborted")
        {
            let reason = get_prop_named(vm, host, signal, "reason").unwrap_or(Value::UNDEFINED);
            return promise_reject(vm, host, reason);
        }
    }
    if method.is_empty() {
        method = "GET".to_owned();
    }
    let resolved_url = with_state(|s| s.resolve_url(&raw_url).map(|u| u.to_string()));
    let resolved = match resolved_url {
        Some(url) => url,
        None => {
            if raw_url
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("data:")
            {
                let reason = type_error_value(vm, host, "Failed to parse URL")?;
                return promise_reject(vm, host, reason);
            }
            raw_url.clone()
        }
    };
    let init_body_present = init.is_object()
        && get_prop_named(vm, host, init, "body")
            .map(|b| !b.is_nullish())
            .unwrap_or(false);
    if (method == "GET" || method == "HEAD") && (input_has_body || init_body_present) {
        let reason = type_error_value(vm, host, "Request with GET/HEAD method cannot have body")?;
        return promise_reject(vm, host, reason);
    }
    let mut headers = fetch_request_headers(vm, host, input, init)?;
    headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("x-kitesurf-"));
    headers.push(("x-kitesurf-resource-type".to_owned(), "Fetch".to_owned()));
    headers.push(("x-kitesurf-credentials".to_owned(), credentials.clone()));
    let mode_header = if mode == "no-cors" { "no-cors" } else { "cors" };
    headers.push(("x-kitesurf-mode".to_owned(), mode_header.to_owned()));
    headers.push(("x-kitesurf-redirect".to_owned(), redirect));
    let (page_origin, page_url) =
        with_state(|s| (s.url.origin().ascii_serialization(), s.url.to_string()));
    let client_referrer = referrer == "about:client" || (referrer.is_empty() && !referrer_given);
    let policy_lower = referrer_policy.trim().to_ascii_lowercase();
    let engine_default_policy = matches!(
        policy_lower.as_str(),
        "" | "origin-when-cross-origin" | "strict-origin-when-cross-origin"
    );
    if !(client_referrer && engine_default_policy) {
        let effective_ref = if client_referrer {
            "about:client"
        } else {
            referrer.as_str()
        };
        let value = resolve_referrer(&page_url, &resolved, effective_ref, &referrer_policy)
            .unwrap_or_else(|| "no-referrer".to_owned());
        headers.push(("x-kitesurf-referrer".to_owned(), value));
    }
    let cross_origin = cross_origin_url(&resolved, &page_origin);
    if !page_origin.is_empty()
        && page_origin != "null"
        && (cross_origin || (method != "GET" && method != "HEAD"))
    {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("origin"));
        headers.push(("origin".to_owned(), page_origin.clone()));
    }
    let body = if method == "GET" || method == "HEAD" {
        Vec::new()
    } else {
        match fetch_request_body(vm, host, input, init, &mut headers) {
            Ok(body) => body,
            Err(_) => {
                let reason = type_error_value(vm, host, "Request body could not be read")?;
                return promise_reject(vm, host, reason);
            }
        }
    };
    if resolved.starts_with("data:") {
        let Some((content_type, bytes)) = data_url_response(&resolved) else {
            let reason = type_error_value(vm, host, "Failed to fetch")?;
            return promise_reject(vm, host, reason);
        };
        let null_body = method == "HEAD";
        let headers = vec![("content-type".to_owned(), content_type)];
        let meta = ResponseMeta {
            url: clean_url(&resolved),
            status: 200,
            status_text: "OK",
            response_type: "basic",
            null_body,
        };
        let body = if null_body { Vec::new() } else { bytes };
        let obj = new_response_object(vm, host, &meta, &headers, &body)?;
        return promise_resolve(vm, host, Value::from_object(obj));
    }
    if resolved.starts_with("blob:") {
        return fetch_blob_url(vm, host, &method, &resolved);
    }
    let use_preloaded = with_state(|s| {
        !s.async_fetch_enabled
            || !(resolved.starts_with("http://") || resolved.starts_with("https://"))
    });
    let response = if use_preloaded {
        with_state_mut(|s| s.fetch_resource(&method, &resolved))
    } else {
        None
    };
    let response_type = response_type_for(&resolved, &page_origin, &mode);
    if response.is_none() && with_state(|s| s.async_fetch_enabled) {
        let promise = start_async_fetch(vm, host, &method, &resolved, headers, body)?;
        return wrap_async_fetch_promise(
            vm,
            host,
            promise,
            response_type,
            clean_url(&resolved),
            credentials == "include",
            &method,
        );
    }
    let (mut status, mut status_text, mut header_pairs, mut body) = match response {
        Some(resp) => {
            let mut response_headers = Vec::new();
            if !resp.content_type.is_empty() {
                response_headers.push(("content-type".to_owned(), resp.content_type));
            }
            (
                resp.status,
                status_text_for(resp.status).to_owned(),
                response_headers,
                resp.body,
            )
        }
        None => (404u16, "Not Found".to_owned(), Vec::new(), Vec::new()),
    };
    let null_body =
        method == "HEAD" || is_null_body_status(status) || response_type == "opaque" || status == 0;
    if response_type == "opaque" {
        status = 0;
        status_text = String::new();
        header_pairs.clear();
        body.clear();
    }
    if null_body {
        body.clear();
    }
    let response_url = if response_type == "opaque" {
        String::new()
    } else {
        clean_url(&resolved).to_owned()
    };
    let meta = ResponseMeta {
        url: &response_url,
        status,
        status_text: &status_text,
        response_type,
        null_body,
    };
    let obj = new_response_object(vm, host, &meta, &header_pairs, &body)?;
    promise_resolve(vm, host, Value::from_object(obj))
}
