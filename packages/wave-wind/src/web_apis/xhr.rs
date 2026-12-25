// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `XMLHttpRequest` implementation and prototype installer.

use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    PendingXhr, install_ctor, install_data, install_method, make_js_array, make_proto, with_state,
    with_state_mut,
};

use super::helpers::{
    arg, arg_string, bool_val, define_hidden, define_hidden_str, define_prop, define_str_prop,
    get_hidden, get_hidden_string, get_prop_bool, get_prop_named, get_prop_str, json_parse,
    new_object_with_proto, proto_of_global, registry_get, registry_set, set_hidden, set_prop_named,
    str_value, this_obj, to_bool,
};
use super::event_init::create_event_obj;
use super::event_dispatch::dispatch_object_event;
use super::timers::timer_schedule;
use super::dom_exception::throw_dom_exception;
use super::encoding::make_uint8_array;
use super::headers::{get_hidden_string_array, set_hidden_string_array};
use super::fetch::{body_value_parts, set_header_if_missing, status_text_for};
use super::blob::new_blob_object;

// XMLHttpRequest

pub(super) fn xhr_dispatch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    event_type: &str,
) {
    let event = create_event_obj(vm, host, "Event", event_type, false, false);
    let _ = dispatch_object_event(vm, host, obj, event);
}

/// One async XHR response delivered by `__ks.deliverXhr`.
pub(crate) struct XhrReply<'a> {
    pub ok: bool,
    pub status: u16,
    pub status_text: &'a str,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub url: &'a str,
}

fn xhr_apply_fields(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    reply: &XhrReply<'_>,
) -> Result<(), JsError> {
    let text = String::from_utf8_lossy(reply.body).into_owned();
    let response_type = get_prop_str(vm, host, Value::from_object(obj), "responseType");
    let response_value = match response_type.as_str() {
        "json" => json_parse(vm, host, &text).unwrap_or(Value::NULL),
        "arraybuffer" => {
            let view = make_uint8_array(vm, host, reply.body)?;
            get_prop_named(vm, host, view, "buffer").unwrap_or(Value::NULL)
        }
        "blob" => {
            let content_type = reply
                .headers
                .iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let blob = new_blob_object(vm, host, reply.body, &content_type)?;
            Value::from_object(blob)
        }
        _ => str_value(vm, &text),
    };
    let this = Value::from_object(obj);
    let _ = set_prop_named(
        vm,
        host,
        this,
        "status",
        Value::from_u32(u32::from(reply.status)),
    );
    let status_text_val = str_value(vm, reply.status_text);
    let _ = set_prop_named(vm, host, this, "statusText", status_text_val);
    let response_url = reply
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-kitesurf-final-url"))
        .map(|(_, v)| v.as_str())
        .unwrap_or(reply.url);
    let response_url_val = str_value(vm, response_url);
    let _ = set_prop_named(vm, host, this, "responseURL", response_url_val);
    if response_type.is_empty() || response_type == "text" {
        let text_val = str_value(vm, &text);
        let _ = set_prop_named(vm, host, this, "responseText", text_val);
    }
    let _ = set_prop_named(vm, host, this, "response", response_value);
    let mut flat = Vec::with_capacity(reply.headers.len() * 2);
    for (k, v) in reply.headers {
        if k.to_ascii_lowercase().starts_with("x-kitesurf-") {
            continue;
        }
        flat.push(k.clone());
        flat.push(v.clone());
    }
    set_hidden_string_array(vm, host, obj, "__ks_resp_headers", &flat)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
    Ok(())
}

pub(super) fn xhr_apply_response(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    response: Option<crate::state::FetchResponse>,
    url: &str,
) -> Result<(), JsError> {
    let (status, status_text, headers, body) = match response {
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
    let reply = XhrReply {
        ok: true,
        status,
        status_text: &status_text,
        headers: &headers,
        body: &body,
        url,
    };
    xhr_apply_fields(vm, host, obj, &reply)
}

/// Applies one host-delivered async XHR reply and dispatches its completion events.
pub(crate) fn xhr_deliver_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    reply: &XhrReply<'_>,
) -> Result<(), JsError> {
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")?;
    if to_bool(vm, aborted) {
        return Ok(());
    }
    if reply.ok {
        xhr_apply_fields(vm, host, obj, reply)?;
        xhr_dispatch(vm, host, obj, "readystatechange");
        xhr_dispatch(vm, host, obj, "load");
        xhr_dispatch(vm, host, obj, "loadend");
    } else {
        let this = Value::from_object(obj);
        let _ = set_prop_named(vm, host, this, "status", Value::from_u32(0));
        let empty = str_value(vm, "");
        let _ = set_prop_named(vm, host, this, "statusText", empty);
        let _ = set_prop_named(vm, host, this, "responseText", empty);
        let _ = set_prop_named(vm, host, this, "response", empty);
        let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
        xhr_dispatch(vm, host, obj, "readystatechange");
        xhr_dispatch(vm, host, obj, "error");
        xhr_dispatch(vm, host, obj, "loadend");
    }
    Ok(())
}

pub(super) fn xhr_finish_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")?;
    if to_bool(vm, aborted) {
        return Ok(());
    }
    let method =
        get_hidden_string(vm, host, obj, "__ks_method")?.unwrap_or_else(|| "GET".to_owned());
    let url = get_hidden_string(vm, host, obj, "__ks_url")?.unwrap_or_default();
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.clone())
    });
    let response = with_state_mut(|s| s.fetch_resource(&method, &resolved));
    xhr_apply_response(vm, host, obj, response, &resolved)?;
    xhr_dispatch(vm, host, obj, "readystatechange");
    xhr_dispatch(vm, host, obj, "load");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(())
}

pub(super) fn xhr_finish_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(obj) = arg(args, 0).as_object() {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "XMLHttpRequest")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    define_prop(vm, host, obj, "status", Value::from_i32(0));
    define_str_prop(vm, host, obj, "statusText", "");
    define_str_prop(vm, host, obj, "responseText", "");
    define_str_prop(vm, host, obj, "response", "");
    define_str_prop(vm, host, obj, "responseURL", "");
    define_str_prop(vm, host, obj, "responseType", "");
    define_prop(vm, host, obj, "timeout", Value::from_i32(0));
    define_prop(vm, host, obj, "withCredentials", Value::FALSE);
    for name in [
        "onreadystatechange",
        "onload",
        "onerror",
        "onloadend",
        "onprogress",
        "onabort",
        "ontimeout",
        "onloadstart",
    ] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    define_hidden_str(vm, host, obj, "__ks_method", "GET");
    define_hidden_str(vm, host, obj, "__ks_url", "");
    define_hidden(vm, host, obj, "__ks_async", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_aborted", Value::FALSE);
    let __req_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_req_headers", __req_headers);
    let __resp_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_resp_headers", __resp_headers);
    Ok(Value::from_object(obj))
}

pub(super) fn xhr_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let method = arg_string(vm, host, args, 0)?.to_uppercase();
    let url = arg_string(vm, host, args, 1)?;
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    }
    let is_async = if arg(args, 2).is_undefined() {
        true
    } else {
        to_bool(vm, arg(args, 2))
    };
    let method_val = str_value(vm, &method);
    let url_val = str_value(vm, &url);
    set_hidden(vm, host, obj, "__ks_method", method_val)?;
    set_hidden(vm, host, obj, "__ks_url", url_val)?;
    set_hidden(vm, host, obj, "__ks_async", bool_val(is_async))?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::FALSE)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(1));
    let _ = set_prop_named(vm, host, this, "status", Value::from_i32(0));
    let __empty = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "statusText", __empty);
    let __empty2 = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "responseText", __empty2);
    let __empty3 = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "response", __empty3);
    xhr_dispatch(vm, host, obj, "readystatechange");
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_set_request_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let value = arg_string(vm, host, args, 1)?;
    let mut flat = get_hidden_string_array(vm, host, obj, "__ks_req_headers")?;
    flat.push(name);
    flat.push(value);
    set_hidden_string_array(vm, host, obj, "__ks_req_headers", &flat)?;
    Ok(Value::UNDEFINED)
}

fn xhr_try_queue_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<bool, JsError> {
    let method =
        get_hidden_string(vm, host, obj, "__ks_method")?.unwrap_or_else(|| "GET".to_owned());
    let url = get_hidden_string(vm, host, obj, "__ks_url")?.unwrap_or_default();
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.clone())
    });
    let eligible = with_state(|s| {
        if !s.async_fetch_enabled || s.fetch_hook.is_some() {
            return false;
        }
        if s.preloaded_resources.contains_key(&resolved) {
            return false;
        }
        if let Some((base, _)) = resolved.split_once('#')
            && s.preloaded_resources.contains_key(base)
        {
            return false;
        }
        true
    });
    if !eligible {
        return Ok(false);
    }
    let flat = get_hidden_string_array(vm, host, obj, "__ks_req_headers")?;
    let mut headers = Vec::with_capacity(flat.len() / 2 + 4);
    let mut i = 0;
    while i + 1 < flat.len() {
        let name = flat[i].clone();
        if !name.to_ascii_lowercase().starts_with("x-kitesurf-") {
            headers.push((name, flat[i + 1].clone()));
        }
        i += 2;
    }
    headers.push(("x-kitesurf-resource-type".to_owned(), "XHR".to_owned()));
    let credentials = if get_prop_bool(vm, host, this, "withCredentials") {
        "include"
    } else {
        "same-origin"
    };
    headers.push(("x-kitesurf-credentials".to_owned(), credentials.to_owned()));
    headers.push(("x-kitesurf-mode".to_owned(), "cors".to_owned()));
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
        let (bytes, content_type) = body_value_parts(vm, host, arg(args, 0))?;
        if let Some(ct) = content_type {
            set_header_if_missing(&mut headers, "content-type", &ct);
        }
        bytes
    };
    with_state_mut(|s| {
        s.next_xhr_id = s.next_xhr_id.wrapping_add(1).max(1);
        let id = s.next_xhr_id;
        s.pending_xhrs.push(PendingXhr {
            id,
            url: resolved,
            method,
            headers,
            body,
            xhr_obj: this,
            emitted: false,
        });
    });
    Ok(true)
}

pub(super) fn xhr_send(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = get_prop_named(vm, host, this, "readyState")?
        .as_i32()
        .unwrap_or(0);
    if ready != 1 {
        return Err(JsError::new(ErrorKind::Error, "InvalidStateError"));
    }
    let is_async = {
        let __v = get_hidden(vm, host, obj, "__ks_async")?;
        to_bool(vm, __v)
    };
    if is_async {
        if xhr_try_queue_async(vm, host, obj, this, args)? {
            return Ok(Value::UNDEFINED);
        }
        let deliver = registry_get(vm, host, "xhrFinish")?;
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![this], false);
    } else {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::TRUE)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
    xhr_dispatch(vm, host, obj, "abort");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_get_response_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut i = 0;
    while i + 1 < flat.len() {
        if flat[i] == name {
            let value = str_value(vm, &flat[i + 1]);
            return Ok(value);
        }
        i += 2;
    }
    Ok(Value::NULL)
}

pub(super) fn xhr_get_all_response_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut out = String::new();
    let mut i = 0;
    while i + 1 < flat.len() {
        out.push_str(&flat[i]);
        out.push_str(": ");
        out.push_str(&flat[i + 1]);
        out.push_str("\r\n");
        i += 2;
    }
    Ok(str_value(vm, &out))
}

pub(super) fn xhr_override_mime_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let mime = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &mime);
    set_hidden(vm, host, obj, "__ks_mime", value)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn install_xhr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.xhr = Some(proto));
    let ctor = install_ctor(vm, host, "XMLHttpRequest", proto, xhr_ctor);
    install_method(vm, host, proto, "open", xhr_open);
    install_method(vm, host, proto, "setRequestHeader", xhr_set_request_header);
    install_method(vm, host, proto, "send", xhr_send);
    install_method(vm, host, proto, "abort", xhr_abort);
    install_method(
        vm,
        host,
        proto,
        "getResponseHeader",
        xhr_get_response_header,
    );
    install_method(
        vm,
        host,
        proto,
        "getAllResponseHeaders",
        xhr_get_all_response_headers,
    );
    install_method(vm, host, proto, "overrideMimeType", xhr_override_mime_type);
    for (name, value) in [
        ("UNSENT", 0),
        ("OPENED", 1),
        ("HEADERS_RECEIVED", 2),
        ("LOADING", 3),
        ("DONE", 4),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
    let finish = {
        let __a = vm.intern("__ks_xhrFinish");
        vm.register_native(__a, xhr_finish_callback)
    };
    let _ = registry_set(vm, host, "xhrFinish", finish);
}
