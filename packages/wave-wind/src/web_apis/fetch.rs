// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Request`, `Response` and `fetch` bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element};

use crate::state::{PendingFetch, install_ctor, install_method, make_proto, with_state, with_state_mut};

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    define_str_prop, get_hidden, get_prop_bool, get_prop_named, get_prop_str, global_value,
    json_parse, json_stringify, new_object_with_proto, promise_reject, promise_resolve,
    proto_of_global, str_value, this_obj, to_bool, value_to_number, value_to_string,
};
use super::encoding::make_uint8_array;
use super::headers::{
    body_to_bytes, bytes_to_js_array, headers_entries, headers_from_init, js_array_to_bytes,
    new_headers_object,
};
use super::blob::new_blob_object;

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
        let data = js_array_to_bytes(vm, host, bytes_val)?;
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
        if is_form_data(vm, host, value) {
            let bytes = serialize_form_data(vm, host, id)?;
            let ct = format!("multipart/form-data; boundary={FORM_BOUNDARY}");
            return Ok((bytes, Some(ct)));
        }
        if let Ok(bytes_val) = get_hidden(vm, host, id, "__ks_blob_bytes")
            && bytes_val.is_object()
        {
            let bytes = js_array_to_bytes(vm, host, bytes_val)?;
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
    let mut credentials = "same-origin".to_owned();
    let mut mode = "cors".to_owned();
    let mut redirect = "follow".to_owned();
    let mut referrer = "about:client".to_owned();
    let mut referrer_policy = String::new();
    let mut keepalive = false;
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
                body_bytes = js_array_to_bytes(vm, host, bytes_val)?;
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
            let ref_text = get_prop_str(vm, host, input, "referrer");
            if !ref_text.is_empty() {
                referrer = ref_text;
            }
            let ref_policy = get_prop_str(vm, host, input, "referrerPolicy");
            if !ref_policy.is_empty() {
                referrer_policy = ref_policy;
            }
            keepalive = get_prop_bool(vm, host, input, "keepalive");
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
        if let Ok(v) = get_prop_named(vm, host, init, "keepalive")
            && !v.is_undefined()
        {
            keepalive = to_bool(vm, v);
        }
        if let Ok(b) = get_prop_named(vm, host, init, "body")
            && !b.is_nullish()
        {
            let (bytes, content_type) = body_value_parts(vm, host, b)?;
            body_bytes = bytes;
            if let Some(ct) = content_type {
                headers = add_header_if_missing(vm, host, headers, "content-type", &ct)?;
            }
        }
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
    define_str_prop(vm, host, obj, "cache", "default");
    define_str_prop(vm, host, obj, "redirect", &redirect);
    define_str_prop(vm, host, obj, "referrer", &referrer);
    define_str_prop(vm, host, obj, "referrerPolicy", &referrer_policy);
    define_str_prop(vm, host, obj, "integrity", "");
    define_prop(vm, host, obj, "keepalive", bool_val(keepalive));
    define_hidden(vm, host, obj, "__ks_req", Value::TRUE);
    define_hidden_str(vm, host, obj, "__ks_url", &resolved);
    let body_arr = bytes_to_js_array(vm, host, &body_bytes);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    Ok(Value::from_object(obj))
}

pub(super) fn request_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    js_array_to_bytes(vm, host, value)
}

pub(super) fn request_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = str_value(vm, &text);
    promise_resolve(vm, host, value)
}

pub(super) fn request_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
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
    let bytes = request_body_bytes(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
    let buffer = get_prop_named(vm, host, view, "buffer")?;
    promise_resolve(vm, host, buffer)
}

pub(super) fn request_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = request_body_bytes(vm, host, this)?;
    let blob = new_blob_object(vm, host, &bytes, "")?;
    promise_resolve(vm, host, Value::from_object(blob))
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
    install_ctor(vm, host, "Request", proto, request_ctor);
    install_method(vm, host, proto, "text", request_text);
    install_method(vm, host, proto, "json", request_json);
    install_method(vm, host, proto, "arrayBuffer", request_array_buffer);
    install_method(vm, host, proto, "blob", request_blob);
    install_method(vm, host, proto, "clone", request_clone);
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

pub(crate) fn new_response_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    url: &str,
    status: u16,
    status_text: &str,
    header_pairs: &[(String, String)],
    body: &[u8],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Response")?;
    let obj = new_object_with_proto(vm, proto);
    let headers = new_headers_object(vm, host, header_pairs)?;
    define_prop(vm, host, obj, "status", Value::from_u32(u32::from(status)));
    define_str_prop(vm, host, obj, "statusText", status_text);
    define_prop(vm, host, obj, "ok", bool_val((200..300).contains(&status)));
    define_str_prop(vm, host, obj, "url", url);
    define_prop(vm, host, obj, "headers", Value::from_object(headers));
    define_prop(vm, host, obj, "redirected", Value::FALSE);
    define_str_prop(vm, host, obj, "type", "default");
    define_prop(vm, host, obj, "bodyUsed", Value::FALSE);
    let body_arr = bytes_to_js_array(vm, host, body);
    define_hidden(vm, host, obj, "__ks_body_bytes", body_arr);
    Ok(obj)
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
    let header_pairs = if init.is_object() {
        match get_prop_named(vm, host, init, "headers") {
            Ok(h) if !h.is_undefined() => {
                let headers_obj = headers_from_init(vm, host, h)?;
                headers_entries(vm, host, headers_obj)?
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let bytes = body_to_bytes(vm, host, body)?;
    let obj = new_response_object(vm, host, "", status, &status_text, &header_pairs, &bytes)?;
    Ok(Value::from_object(obj))
}

pub(super) fn response_body_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Vec<u8>, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_body_bytes")?;
    js_array_to_bytes(vm, host, value)
}

pub(super) fn response_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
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
    let text = String::from_utf8_lossy(&bytes).into_owned();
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
    let view = make_uint8_array(vm, host, &bytes)?;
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
    let content_type = {
        let headers = get_prop_named(vm, host, this, "headers")?;
        let headers_obj = headers.as_object();
        if let Some(hid) = headers_obj {
            let pairs = headers_entries(vm, host, hid)?;
            pairs
                .into_iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v)
                .unwrap_or_default()
        } else {
            String::new()
        }
    };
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
    let header_pairs = match get_prop_named(vm, host, this, "headers") {
        Ok(h) if h.is_object() => headers_entries(vm, host, h.as_object().unwrap())?,
        _ => Vec::new(),
    };
    let _ = obj;
    let clone = new_response_object(vm, host, &url, status, &status_text, &header_pairs, &bytes)?;
    Ok(Value::from_object(clone))
}

pub(super) fn response_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let view = make_uint8_array(vm, host, &bytes)?;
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
    let obj = new_response_object(
        vm,
        host,
        "",
        status,
        &status_text,
        &headers,
        text.as_bytes(),
    )?;
    Ok(Value::from_object(obj))
}

pub(super) fn response_static_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = new_response_object(vm, host, "", 0, "", &[], &[])?;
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
    let obj = new_response_object(
        vm,
        host,
        &url,
        status,
        status_text_for(status),
        &headers,
        &[],
    )?;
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
    let data = bytes_to_js_array(vm, host, body);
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

pub(super) fn response_formdata(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let bytes = response_body_bytes(vm, host, this)?;
    let headers_val = get_prop_named(vm, host, this, "headers")?;
    let pairs = match headers_val.as_object() {
        Some(id) => headers_entries(vm, host, id)?,
        None => Vec::new(),
    };
    let content_type = pairs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let entries = if essence == "multipart/form-data" {
        let boundary = content_type_param(content_type, "boundary").unwrap_or_default();
        multipart_entries(vm, host, &bytes, &boundary)?
    } else if essence == "application/x-www-form-urlencoded" {
        urlencoded_entries(vm, &bytes)
    } else {
        let reason = str_value(vm, "TypeError: Unsupported content type for formData()");
        return promise_reject(vm, host, reason);
    };
    let proto = proto_of_global(vm, host, "FormData")?;
    let form = new_object_with_proto(vm, proto);
    super::form_data::form_store(vm, host, form, &entries)?;
    promise_resolve(vm, host, Value::from_object(form))
}

pub(super) fn install_response(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.response = Some(proto));
    let ctor = install_ctor(vm, host, "Response", proto, response_ctor);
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
            body = js_array_to_bytes(vm, host, bytes_val)?;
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
    if let Some(id) = input.as_object() {
        let is_req = get_hidden(vm, host, id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            raw_url = get_prop_str(vm, host, input, "url");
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
    let resolved = with_state(|s| {
        s.resolve_url(&raw_url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| raw_url.clone())
    });
    let mut headers = fetch_request_headers(vm, host, input, init)?;
    headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("x-kitesurf-"));
    headers.push(("x-kitesurf-resource-type".to_owned(), "Fetch".to_owned()));
    headers.push(("x-kitesurf-credentials".to_owned(), credentials));
    let mode_header = if mode == "no-cors" { "no-cors" } else { "cors" };
    headers.push(("x-kitesurf-mode".to_owned(), mode_header.to_owned()));
    headers.push(("x-kitesurf-redirect".to_owned(), redirect));
    if !referrer.is_empty() && referrer != "about:client" {
        headers.push(("x-kitesurf-referrer".to_owned(), referrer));
    }
    let page_origin = with_state(|s| s.url.origin().ascii_serialization());
    if !page_origin.is_empty() && page_origin != "null" {
        let cross_origin = with_state(|s| {
            s.resolve_url(&resolved)
                .map(|u| u.origin().ascii_serialization() != s.url.origin().ascii_serialization())
                .unwrap_or(false)
        });
        if cross_origin || (method != "GET" && method != "HEAD") {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("origin"));
            headers.push(("origin".to_owned(), page_origin));
        }
    }
    let body = if method == "GET" || method == "HEAD" {
        Vec::new()
    } else {
        fetch_request_body(vm, host, input, init, &mut headers)?
    };
    let use_preloaded = with_state(|s| {
        !s.async_fetch_enabled
            || !(resolved.starts_with("http://") || resolved.starts_with("https://"))
    });
    let response = if use_preloaded {
        with_state_mut(|s| s.fetch_resource(&method, &resolved))
    } else {
        None
    };
    if response.is_none() && with_state(|s| s.async_fetch_enabled) {
        return start_async_fetch(vm, host, &method, &resolved, headers, body);
    }
    let (status, status_text, header_pairs, body) = match response {
        Some(resp) => {
            let mut headers = Vec::new();
            if !resp.content_type.is_empty() {
                headers.push(("content-type".to_owned(), resp.content_type));
            }
            (
                resp.status,
                status_text_for(resp.status).to_owned(),
                headers,
                resp.body,
            )
        }
        None => (404u16, "Not Found".to_owned(), Vec::new(), Vec::new()),
    };
    let obj = new_response_object(
        vm,
        host,
        &resolved,
        status,
        &status_text,
        &header_pairs,
        &body,
    )?;
    promise_resolve(vm, host, Value::from_object(obj))
}
