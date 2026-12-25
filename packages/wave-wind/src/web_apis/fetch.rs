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
    arg, arg_string, bool_val, define_hidden, define_hidden_str, define_prop, define_str_prop,
    get_hidden, get_prop_bool, get_prop_named, get_prop_str, global_value, json_parse,
    json_stringify, new_object_with_proto, promise_reject, promise_resolve, proto_of_global,
    str_value, this_obj, to_bool, value_to_number, value_to_string,
};
use super::encoding::make_uint8_array;
use super::headers::{
    body_to_bytes, bytes_to_js_array, headers_entries, headers_from_init, js_array_to_bytes,
    new_headers_object,
};
use super::blob::new_blob_object;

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
        if let Ok(b) = get_prop_named(vm, host, init, "body")
            && !b.is_nullish()
        {
            body_bytes = body_to_bytes(vm, host, b)?;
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
    define_str_prop(vm, host, obj, "mode", "cors");
    define_str_prop(vm, host, obj, "credentials", "same-origin");
    define_str_prop(vm, host, obj, "cache", "default");
    define_str_prop(vm, host, obj, "redirect", "follow");
    define_str_prop(vm, host, obj, "referrer", "about:client");
    define_str_prop(vm, host, obj, "integrity", "");
    define_prop(vm, host, obj, "keepalive", Value::FALSE);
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

pub(super) fn install_response(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.response = Some(proto));
    let ctor = install_ctor(vm, host, "Response", proto, response_ctor);
    install_method(vm, host, proto, "text", response_text);
    install_method(vm, host, proto, "json", response_json);
    install_method(vm, host, proto, "arrayBuffer", response_array_buffer);
    install_method(vm, host, proto, "blob", response_blob);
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
        body = body_to_bytes(vm, host, b)?;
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
    if let Some(id) = input.as_object() {
        let is_req = get_hidden(vm, host, id, "__ks_req")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if is_req {
            method = get_prop_str(vm, host, input, "method");
            raw_url = get_prop_str(vm, host, input, "url");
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
    let response = with_state_mut(|s| s.fetch_resource(&method, &resolved));
    if response.is_none() && with_state(|s| s.async_fetch_enabled) {
        let headers = fetch_request_headers(vm, host, input, init)?;
        let body = fetch_request_body(vm, host, input, init)?;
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
