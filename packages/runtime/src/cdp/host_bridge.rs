// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host bridge `__ks.*` commands: async fetch delivery, console/cookie/binding draining,
//! virtual timer pumping, cookie sync, web storage sync, host bindings and init scripts.

use std::cell::RefCell;
use std::rc::Rc;

use wind::builtins::typed_array::view::write_view_bytes;
use wind::error::JsError;
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_property, is_callable};

use crate::state::{
    SameDocNavRecord, StateGuard, StorageEventOp, TimerEntry, TimerQueue, WaveWindHost,
    WaveWindState, WorkerOutboundEvent, WsOutboundEvent, install_data, make_js_array, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement};

use super::dispatch::{opt_bool, opt_f64, opt_str, require_str};
use super::json::{CdpError, CdpResult, Json, json_obj};

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) fn dispatch_host_bridge(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> CdpResult {
    match method {
        "__ks.enableAsyncFetch" => cdp_enable_async_fetch(engine, params),
        "__ks.deliverFetch" => cdp_deliver_fetch(engine, params),
        "__ks.drainHostEvents" => cdp_drain_host_events(engine, params),
        "__ks.pumpTimers" => cdp_pump_timers(engine, params),
        "__ks.syncCookies" => cdp_sync_cookies(engine, params),
        "__ks.webStorage" => cdp_web_storage(engine, params),
        "__ks.installBindings" => cdp_install_bindings(engine, params),
        "__ks.setInitScripts" => cdp_set_init_scripts(engine, params),
        "__ks.deliverWorkerEvent" => cdp_deliver_worker_event(engine, params),
        "__ks.deliverCryptoResult" => cdp_deliver_crypto_result(engine, params),
        "__ks.deliverWsEvent" => cdp_deliver_ws_event(engine, params),
        "__ks.deliverXhr" => cdp_deliver_xhr(engine, params),
        "__ks.deliverScriptLoad" => cdp_deliver_script_load(engine, params),
        "__ks.deliverStyleLoad" => cdp_deliver_style_load(engine, params),
        "__ks.deliverImageLoad" => cdp_deliver_image_load(engine, params),
        "__ks.seedRuntime" => cdp_seed_runtime(engine, params),
        "__ks.documentBaseUrl" => cdp_document_base_url(engine, params),
        _ => Err(CdpError::new(-32601, format!("Method not found: {method}"))),
    }
}

fn ok_true() -> CdpResult {
    Ok(json_obj(vec![("ok", Json::Bool(true))]))
}

// ---------------------------------------------------------------------------
// Base64
// ---------------------------------------------------------------------------

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let Some(val) = b64_val(byte) else {
            continue;
        };
        buffer = (buffer << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn json_pair(item: &Json) -> Option<(String, String)> {
    let Json::Array(pair) = item else {
        return None;
    };
    let key = pair.first()?.as_str()?.to_owned();
    let value = pair.get(1)?.as_str()?.to_owned();
    Some((key, value))
}

fn parse_pairs_param(value: Option<&Json>) -> Vec<(String, String)> {
    match value {
        Some(Json::Array(items)) => items.iter().filter_map(json_pair).collect(),
        _ => Vec::new(),
    }
}

fn json_pairs(pairs: &[(String, String)]) -> Json {
    Json::Array(
        pairs
            .iter()
            .map(|(key, value)| {
                Json::Array(vec![Json::String(key.clone()), Json::String(value.clone())])
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Wind object helpers
// ---------------------------------------------------------------------------

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED)
}

fn proto_of_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Result<Option<ObjectId>, JsError> {
    let ctor = global_value(vm, ctor_name);
    if !ctor.is_object() {
        return Ok(None);
    }
    let atom = vm.intern("prototype");
    let proto = get_property(vm, host, ctor, atom)?;
    Ok(proto.as_object())
}

fn new_object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class2, header)
}

fn new_headers_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pairs: &[(String, String)],
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "Headers")?;
    let obj = new_object_with_proto(vm, proto);
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (key, value) in pairs {
        flat.push(intern_js_str(vm, key));
        flat.push(intern_js_str(vm, value));
    }
    let array = make_js_array(vm, host, &flat, None);
    install_data(vm, host, obj, "__ks_entries", array, true, false, true);
    Ok(obj)
}

fn status_text_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

fn new_response_object(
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
    let ok = if (200..300).contains(&status) {
        Value::TRUE
    } else {
        Value::FALSE
    };
    install_data(
        vm,
        host,
        obj,
        "status",
        Value::from_u32(u32::from(status)),
        true,
        false,
        true,
    );
    let status_text_val = intern_js_str(vm, status_text);
    install_data(
        vm,
        host,
        obj,
        "statusText",
        status_text_val,
        true,
        false,
        true,
    );
    install_data(vm, host, obj, "ok", ok, true, false, true);
    let url_val = intern_js_str(vm, url);
    install_data(vm, host, obj, "url", url_val, true, false, true);
    install_data(
        vm,
        host,
        obj,
        "headers",
        Value::from_object(headers),
        true,
        false,
        true,
    );
    install_data(vm, host, obj, "redirected", Value::FALSE, true, false, true);
    let default_val = intern_js_str(vm, "default");
    install_data(vm, host, obj, "type", default_val, true, false, true);
    install_data(vm, host, obj, "bodyUsed", Value::FALSE, true, false, true);
    let body_array = response_body_value(vm, host, body);
    install_data(
        vm,
        host,
        obj,
        "__ks_body_bytes",
        body_array,
        true,
        false,
        true,
    );
    Ok(obj)
}

// Stores the delivered body in a compact Uint8Array instead of a JS Array of boxed values.
fn response_body_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, body: &[u8]) -> Value {
    let Ok(len) = u32::try_from(body.len()) else {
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
    let _ = write_view_bytes(vm, array, 0, body);
    array
}

fn make_type_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    message: &str,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "TypeError");
    let msg = intern_js_str(vm, message);
    if ctor.is_object() {
        return vm.construct_value_with_target(host, ctor, &[msg], ctor);
    }
    Ok(msg)
}

// ---------------------------------------------------------------------------
// Host bindings
// ---------------------------------------------------------------------------

pub(crate) fn install_binding_functions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &Rc<RefCell<WaveWindState>>,
    names: &[String],
) {
    let Some(global) = vm.global_object else {
        return;
    };
    for name in names {
        let index = binding_index(state, name);
        let Ok(magic) = u16::try_from(index) else {
            continue;
        };
        let atom = vm.intern(name);
        let func = vm.register_magic_native(atom, binding_invoke, magic);
        install_data(vm, host, global, name, func, true, false, true);
    }
}

fn binding_index(state: &Rc<RefCell<WaveWindState>>, name: &str) -> usize {
    let mut s = state.borrow_mut();
    if let Some(index) = s.binding_names.iter().position(|existing| existing == name) {
        return index;
    }
    s.binding_names.push(name.to_owned());
    s.binding_names.len() - 1
}

fn binding_invoke(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(name) = with_state(|s| s.binding_names.get(magic as usize).cloned()) else {
        return Ok(Value::UNDEFINED);
    };
    let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let payload = stringify_value(vm, host, arg);
    with_state_mut(|s| s.binding_calls.push((name, payload)));
    Ok(Value::UNDEFINED)
}

fn stringify_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> String {
    if value.is_string() || value.is_number() || value.is_bool() || value.is_nullish() {
        return with_js_str(vm, value, |text| text.to_owned());
    }
    if value.is_object() {
        let atom = vm.intern("toString");
        if let Ok(func) = get_property(vm, host, value, atom)
            && is_callable(vm, func)
            && let Ok(result) = vm.call_value(func, value, &[], host)
            && !result.is_object()
        {
            return with_js_str(vm, result, |text| text.to_owned());
        }
    }
    let string_ctor = global_value(vm, "String");
    if is_callable(vm, string_ctor)
        && let Ok(result) = vm.call_value(string_ctor, Value::UNDEFINED, &[value], host)
    {
        return with_js_str(vm, result, |text| text.to_owned());
    }
    with_js_str(vm, value, |text| text.to_owned())
}

// ---------------------------------------------------------------------------
// Timers and microtasks
// ---------------------------------------------------------------------------

fn next_timer_ms(state: &WaveWindState) -> Option<f64> {
    let mut min_due: Option<f64> = None;
    for entry in &state.timers.entries {
        if entry.cancelled {
            continue;
        }
        min_due = Some(match min_due {
            Some(current) => current.min(entry.due_ms),
            None => entry.due_ms,
        });
    }
    min_due.map(|due| (due - state.timers.now_ms).max(0.0))
}

fn next_timer_json(state: &WaveWindState) -> Json {
    match next_timer_ms(state) {
        Some(ms) => Json::Number(ms),
        None => Json::Null,
    }
}

// A frame tick rounded a millisecond or two short of the next rAF must still fire it, so snap
// the clock forward to the earliest nearly-due frame callback when nothing is due yet.
fn snap_near_raf_due(timers: &mut TimerQueue) {
    let now = timers.now_ms;
    if timers
        .entries
        .iter()
        .any(|e| !e.cancelled && e.due_ms <= now)
    {
        return;
    }
    let raf_due = timers
        .entries
        .iter()
        .filter(|e| !e.cancelled && e.is_raf && e.due_ms > now && e.due_ms <= now + 16.0)
        .map(|e| e.due_ms)
        .reduce(f64::min);
    if let Some(due) = raf_due {
        timers.now_ms = due;
    }
}

fn settle_host_jobs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Err(err) = wind::builtins::promise::drain_microtasks(vm, &mut *host, 256) {
        with_state_mut(|s| s.errors.push(format!("{err:?}")));
    }
    crate::observers::flush_mutation_observers(vm, &mut *host);
    crate::observers::flush_layout_observers(vm, &mut *host);
}

fn make_idle_deadline(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let obj = new_object_with_proto(vm, None);
    install_data(vm, host, obj, "didTimeout", Value::FALSE, true, false, true);
    Value::from_object(obj)
}

fn timer_call_args(entry: &TimerEntry, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Vec<Value> {
    if entry.interval_ms == Some(-1.0) {
        return vec![make_idle_deadline(vm, host)];
    }
    let mut args = entry.args.clone();
    if entry.is_raf && args.is_empty() {
        let now = with_state(|s| s.timers.now_ms);
        args.push(Value::from_number(now));
    }
    args
}

fn invoke_timer_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entry: &TimerEntry,
    args: &[Value],
) -> Result<Value, JsError> {
    if is_callable(vm, entry.callback) {
        let global = vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        return vm.call_value(entry.callback, global, args, host);
    }
    if let Some(sid) = entry.callback.as_string() {
        let source = vm.heap.string_lossy(sid).unwrap_or_default();
        return vm.eval_source(&source, host);
    }
    Ok(Value::UNDEFINED)
}

fn fire_due_timers(vm: &mut Vm, host: &mut WaveWindHost, limit: usize) -> usize {
    let mut fired = 0usize;
    while fired < limit {
        let _ = wind::builtins::promise::drain_microtasks(vm, &mut *host, 64);
        crate::observers::flush_mutation_observers(vm, &mut *host);
        let next = with_state_mut(|s| s.timers.pop_next(false, 0.0));
        let Some(entry) = next else {
            break;
        };
        if let Some(interval) = entry.interval_ms
            && interval > 0.0
        {
            let due = with_state(|s| s.timers.now_ms) + interval;
            with_state_mut(|s| {
                s.timers.entries.push(TimerEntry {
                    id: entry.id,
                    due_ms: due,
                    interval_ms: Some(interval),
                    callback: entry.callback,
                    args: entry.args.clone(),
                    is_raf: false,
                    cancelled: false,
                });
            });
        }
        let call_args = timer_call_args(&entry, vm, &mut *host);
        let result = invoke_timer_callback(vm, &mut *host, &entry, &call_args);
        if let Err(err) = result {
            with_state_mut(|s| s.errors.push(format!("{err:?}")));
        }
        fired += 1;
    }
    settle_host_jobs(vm, &mut *host);
    fired
}

// ---------------------------------------------------------------------------
// `__ks.*` command handlers
// ---------------------------------------------------------------------------

fn cdp_enable_async_fetch(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let enabled = params
        .get("enabled")
        .and_then(Json::as_bool)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: enabled"))?;
    engine.state.borrow_mut().async_fetch_enabled = enabled;
    ok_true()
}

const FETCH_DELIVER_GC_BYTES: usize = 256 * 1024;

fn cdp_deliver_fetch(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let id = params
        .get("id")
        .and_then(Json::as_u32)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: id"))?;
    let ok = opt_bool(params, "ok").unwrap_or(false);
    let status = opt_f64(params, "status").unwrap_or(200.0).max(0.0) as u16;
    let status_text = opt_str(params, "statusText")
        .map(str::to_owned)
        .unwrap_or_else(|| status_text_for(status).to_owned());
    let url = opt_str(params, "url").unwrap_or("").to_owned();
    let headers = parse_pairs_param(params.get("headers"));
    let body = base64_decode(opt_str(params, "bodyBase64").unwrap_or(""));
    let error_message = opt_str(params, "error")
        .unwrap_or("TypeError: Failed to fetch")
        .to_owned();
    let pending = {
        let mut s = engine.state.borrow_mut();
        let index = s.pending_fetches.iter().position(|pf| pf.id == id);
        index.map(|i| s.pending_fetches.remove(i))
    };
    let Some(pending) = pending else {
        return ok_true();
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let call_result = vm.with_rooted([pending.resolve_fn, pending.reject_fn], |vm| {
        if ok {
            let resp =
                new_response_object(vm, &mut host, &url, status, &status_text, &headers, &body)?;
            vm.call_value(
                pending.resolve_fn,
                Value::UNDEFINED,
                &[Value::from_object(resp)],
                &mut host,
            )
        } else {
            let err = make_type_error(vm, &mut host, &error_message)?;
            vm.call_value(pending.reject_fn, Value::UNDEFINED, &[err], &mut host)
        }
    });
    if let Err(err) = call_result {
        state.borrow_mut().errors.push(format!("{err:?}"));
    }
    settle_host_jobs(vm, &mut host);
    if body.len() >= FETCH_DELIVER_GC_BYTES {
        let _ = vm.collect_garbage(&mut host);
    }
    ok_true()
}

fn worker_id_param(params: &Json) -> Option<u32> {
    match params.get("workerId") {
        Some(Json::Number(value)) if *value > 0.0 => Some(*value as u32),
        Some(Json::String(text)) => text.trim_start_matches('w').parse::<u32>().ok(),
        _ => None,
    }
}

/// Delivers one incoming worker message or error event onto the page's `Worker` object.
pub(super) fn cdp_deliver_worker_event(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let Some(worker_id) = worker_id_param(params) else {
        return ok_true();
    };
    let key = format!("w{worker_id}");
    let worker_obj = {
        let s = engine.state.borrow();
        s.workers.get(&key).and_then(|value| value.as_object())
    };
    let Some(worker_obj) = worker_obj else {
        return ok_true();
    };
    let kind = opt_str(params, "kind")
        .or_else(|| opt_str(params, "type"))
        .unwrap_or("")
        .to_owned();
    let data_json = opt_str(params, "dataJson")
        .map(str::to_owned)
        .or_else(|| params.get("data").map(Json::to_json_string));
    let message = opt_str(params, "message").unwrap_or("").to_owned();
    let filename = opt_str(params, "filename").unwrap_or("").to_owned();
    let lineno = opt_f64(params, "lineno").unwrap_or(0.0);
    let colno = opt_f64(params, "colno").unwrap_or(0.0);
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let delivery = crate::web_apis::WorkerEventDelivery {
        kind: &kind,
        data_json: data_json.as_deref(),
        message: &message,
        filename: &filename,
        lineno,
        colno,
    };
    let result = crate::web_apis::worker_deliver_event(vm, &mut host, worker_obj, &delivery);
    if let Err(err) = result {
        state.borrow_mut().errors.push(format!("{err:?}"));
    }
    if kind == "closed" || kind == "loadError" {
        state.borrow_mut().workers.remove(&key);
    }
    settle_host_jobs(vm, &mut host);
    if data_json
        .as_deref()
        .is_some_and(|text| text.len() >= DELIVERED_SCRIPT_GC_BYTES)
    {
        let _ = vm.collect_garbage(&mut host);
    }
    ok_true()
}

const XHR_DELIVER_GC_BYTES: usize = 16 * 1024;
const CRYPTO_RESULT_HOOK: &str = "__ks_deliver_crypto_result";
const WS_EVENT_HOOK: &str = "__ks_deliver_ws_event";

fn global_prop_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Value {
    let Some(global) = vm.global_object else {
        return Value::UNDEFINED;
    };
    let atom = vm.intern(name);
    get_property(vm, host, Value::from_object(global), atom).unwrap_or(Value::UNDEFINED)
}

fn invoke_page_delivery_hook(engine: &mut crate::WaveWindEngine, hook_name: &str, params: &Json) {
    let payload = params.to_json_string();
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let hook = global_prop_value(vm, &mut host, hook_name);
    if is_callable(vm, hook) {
        let arg = intern_js_str(vm, &payload);
        let result = vm.with_rooted([hook, arg], |vm| {
            vm.call_value(hook, Value::UNDEFINED, &[arg], &mut host)
        });
        if let Err(err) = result {
            state.borrow_mut().errors.push(format!("{err:?}"));
        }
    }
    settle_host_jobs(vm, &mut host);
}

pub(super) fn cdp_deliver_crypto_result(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    invoke_page_delivery_hook(engine, CRYPTO_RESULT_HOOK, params);
    ok_true()
}

pub(super) fn cdp_deliver_ws_event(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    invoke_page_delivery_hook(engine, WS_EVENT_HOOK, params);
    ok_true()
}

/// Delivers one async XHR reply onto its `XMLHttpRequest` object and fires its events.
pub(super) fn cdp_deliver_xhr(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let id = params
        .get("id")
        .and_then(Json::as_u32)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: id"))?;
    let ok = opt_bool(params, "ok").unwrap_or(false);
    let status = opt_f64(params, "status").unwrap_or(0.0).max(0.0) as u16;
    let status_text = opt_str(params, "statusText")
        .map(str::to_owned)
        .unwrap_or_else(|| status_text_for(status).to_owned());
    let headers = parse_pairs_param(params.get("headers"));
    let body = base64_decode(opt_str(params, "bodyBase64").unwrap_or(""));
    let pending = {
        let mut s = engine.state.borrow_mut();
        let index = s.pending_xhrs.iter().position(|pending| pending.id == id);
        index.map(|i| s.pending_xhrs.remove(i))
    };
    let Some(pending) = pending else {
        return ok_true();
    };
    let Some(obj) = pending.xhr_obj.as_object() else {
        return ok_true();
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let reply = crate::web_apis::XhrReply {
        ok,
        status,
        status_text: &status_text,
        headers: &headers,
        body: &body,
        url: &pending.url,
    };
    let result = crate::web_apis::xhr_deliver_async(vm, &mut host, obj, &reply);
    if let Err(err) = result {
        state.borrow_mut().errors.push(format!("{err:?}"));
    }
    settle_host_jobs(vm, &mut host);
    if body.len() >= XHR_DELIVER_GC_BYTES {
        let _ = vm.collect_garbage(&mut host);
    }
    ok_true()
}

fn same_doc_nav_json(nav: SameDocNavRecord) -> Json {
    let mut pairs = vec![
        ("url", Json::String(nav.url)),
        (
            "navigationType",
            Json::String(nav.navigation_type.to_owned()),
        ),
        ("kind", Json::String(nav.kind.to_owned())),
        ("previousUrl", Json::String(nav.previous_url)),
    ];
    if let Some(delta) = nav.history_delta {
        pairs.push(("historyDelta", Json::Number(f64::from(delta))));
    }
    if let Some(handling) = nav.history_handling {
        pairs.push(("historyHandling", Json::String(handling.to_owned())));
    }
    json_obj(pairs)
}

fn exception_entry_json(url: &str, message: String) -> Json {
    json_obj(vec![
        ("timestamp", Json::Number(0.0)),
        ("text", Json::String("Uncaught".to_owned())),
        ("scriptId", Json::String(String::new())),
        ("url", Json::String(url.to_owned())),
        ("className", Json::String("Error".to_owned())),
        ("message", Json::String(message)),
        ("stack", Json::String(String::new())),
    ])
}

fn register_document_iframes(engine: &mut crate::WaveWindEngine) {
    let _ = crate::cdp::frames::cdp_page_get_frame_tree(engine, &Json::Object(Vec::new()));
    let state = Rc::clone(&engine.state);
    let s = state.borrow();
    let root = s.page.document_root();
    let base = s.page.doc.base_url().clone();
    for node in s.page.get_elements_by_tag_name(root, "iframe") {
        crate::cdp::frames::on_iframe_inserted(&s.page, node, &base);
    }
}

pub(super) fn cdp_deliver_script_load(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let id = params
        .get("id")
        .and_then(Json::as_u32)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: id"))?;
    let ok = opt_bool(params, "ok").unwrap_or(false);
    let source = opt_str(params, "source").unwrap_or("").to_owned();
    let pending = {
        let mut s = engine.state.borrow_mut();
        let index = s.pending_script_loads.iter().position(|load| load.id == id);
        index.map(|i| s.pending_script_loads.remove(i))
    };
    let Some(pending) = pending else {
        return ok_true();
    };
    let Some(node) = wave_dom::NodeId::from_raw(pending.node_raw) else {
        return ok_true();
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let node_live = state.borrow().page.doc.links(node).is_some();
    if !node_live {
        return ok_true();
    }
    if ok {
        execute_delivered_script(
            engine,
            &mut host,
            node,
            &source,
            &pending.url,
            pending.is_module,
        );
        super::runtime::dispatch_node_event(engine, &mut host, node, "load");
    } else {
        crate::mark_script_started(node);
        super::runtime::dispatch_node_event(engine, &mut host, node, "error");
    }
    super::runtime::drain_script_jobs(engine, &mut host);
    super::runtime::flush_pending_resources(engine, &mut host);
    let ready_now = {
        let s = engine.state.borrow();
        s.deferred_dom_ready && s.pending_script_loads.is_empty()
    };
    if ready_now {
        engine.state.borrow_mut().deferred_dom_ready = false;
        let _ = engine.finish_dom_ready(&mut host);
        super::runtime::flush_pending_resources(engine, &mut host);
    }
    ok_true()
}

const DELIVERED_SCRIPT_GC_BYTES: usize = 64 * 1024;

fn execute_delivered_script(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: wave_dom::NodeId,
    code: &str,
    name: &str,
    is_module: bool,
) {
    let large = code.len() >= DELIVERED_SCRIPT_GC_BYTES;
    crate::mark_script_started(node);
    if !is_module {
        engine.state.borrow_mut().current_script = Some(node);
    }
    if large {
        let _ = engine.realm.vm.collect_garbage(host);
    }
    let result = engine.realm.vm.eval_source_named(host, code, Some(name));
    engine.state.borrow_mut().current_script = None;
    if let Err(err) = result {
        engine
            .state
            .borrow_mut()
            .errors
            .push(format!("{name}: {err:?}"));
    }
    super::runtime::drain_script_jobs(engine, host);
    if large {
        let _ = engine.realm.vm.collect_garbage(host);
    }
}

pub(super) fn cdp_deliver_style_load(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let id = params
        .get("id")
        .and_then(Json::as_u32)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: id"))?;
    let ok = opt_bool(params, "ok").unwrap_or(false);
    let css = opt_str(params, "css").unwrap_or("").to_owned();
    let pending = {
        let mut s = engine.state.borrow_mut();
        let index = s.pending_style_loads.iter().position(|load| load.id == id);
        index.map(|i| s.pending_style_loads.remove(i))
    };
    let Some(pending) = pending else {
        return ok_true();
    };
    let Some(node) = wave_dom::NodeId::from_raw(pending.node_raw) else {
        return ok_true();
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let node_live = state.borrow().page.doc.links(node).is_some();
    if !node_live {
        return ok_true();
    }
    if ok {
        {
            let mut s = engine.state.borrow_mut();
            s.page.doc.add_linked_stylesheet(node, &css, None);
            s.page.mark_mutated();
        }
        super::runtime::dispatch_node_event(engine, &mut host, node, "load");
    } else {
        super::runtime::dispatch_node_event(engine, &mut host, node, "error");
    }
    super::runtime::drain_script_jobs(engine, &mut host);
    super::runtime::flush_pending_resources(engine, &mut host);
    ok_true()
}

pub(super) fn cdp_deliver_image_load(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let id = params
        .get("id")
        .and_then(Json::as_u32)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: id"))?;
    let ok = opt_bool(params, "ok").unwrap_or(false);
    let width = params.get("width").and_then(Json::as_u32).unwrap_or(0);
    let height = params.get("height").and_then(Json::as_u32).unwrap_or(0);
    let pending = {
        let mut s = engine.state.borrow_mut();
        let index = s.pending_image_loads.iter().position(|load| load.id == id);
        let removed = index.map(|i| s.pending_image_loads.remove(i));
        s.dispatched_image_loads.remove(&id);
        removed
    };
    let Some(pending) = pending else {
        return ok_true();
    };
    let Some(node) = wave_dom::NodeId::from_raw(pending.node_raw) else {
        return ok_true();
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let node_live = state.borrow().page.doc.element(node).is_some_and(|el| {
        let doc = &state.borrow().page.doc;
        let tag: &str = doc.tag_name(el).as_ref();
        tag == "img"
    });
    if !node_live {
        return ok_true();
    }
    let src_matches = {
        let s = engine.state.borrow();
        let raw = s
            .page
            .get_attribute(node, &markup5ever::LocalName::from("src"))
            .map(|(_, value)| value.to_owned());
        raw.is_some_and(|raw| {
            let trimmed = raw.trim();
            trimmed == pending.url.as_str()
                || s.resolve_url(trimmed)
                    .is_some_and(|u| u.as_str() == pending.url.as_str())
        })
    };
    if !src_matches {
        return ok_true();
    }
    let loaded = {
        let mut s = engine.state.borrow_mut();
        apply_delivered_image(&mut s, node, &pending.url, ok, width, height)
    };
    let event_type = if loaded { "load" } else { "error" };
    super::runtime::dispatch_node_event(engine, &mut host, node, event_type);
    super::runtime::drain_script_jobs(engine, &mut host);
    super::runtime::flush_pending_resources(engine, &mut host);
    let detached = engine
        .state
        .borrow()
        .page
        .doc
        .links(node)
        .is_some_and(|links| links.parent.is_none());
    if ok && detached {
        // Keep `resources.images` intact so multi-image loaders (such as 6-face WebGL cubemaps)
        // can still upload earlier faces after the last `onload`, but drop the duplicate preload.
        let mut s = engine.state.borrow_mut();
        drop_preloaded_image_copy(&mut s, &pending.url);
    }
    ok_true()
}

/// Removes the duplicate `preloaded_resources` copy once `resources.images` holds the bytes.
fn drop_preloaded_image_copy(state: &mut WaveWindState, url: &str) {
    let base = url.split_once('#').map_or(url, |(base, _)| base);
    if !state.resources.image_by_url.contains_key(url)
        && !state.resources.image_by_url.contains_key(base)
    {
        return;
    }
    state.preloaded_resources.remove(url);
    if base != url {
        state.preloaded_resources.remove(base);
    }
}

/// Applies a delivered `<img>` response to its replaced state, preferring decoded resource dims.
fn apply_delivered_image(
    state: &mut WaveWindState,
    node: wave_dom::NodeId,
    url: &str,
    ok: bool,
    width: u32,
    height: u32,
) -> bool {
    if ok {
        crate::resources::load_page_resources(state);
        let mut entry = state.resources.image_entry(url);
        if entry.is_none()
            && let Some((base, _)) = url.split_once('#')
        {
            entry = state.resources.image_entry(base);
        }
        let dims = entry
            .map(|(_, w, h)| (w, h))
            .filter(|&(w, h)| w > 0 && h > 0)
            .or_else(|| (width > 0 && height > 0).then_some((width, height)));
        if let Some((w, h)) = dims {
            set_image_replaced(state, node, url, w, h, true, false);
            return true;
        }
    }
    state.resources.image_failed.insert(url.to_owned());
    set_image_replaced(state, node, url, 0, 0, false, true);
    false
}

/// Stores loaded or failed image dimensions on `node` and invalidates its box and paint.
fn set_image_replaced(
    state: &mut WaveWindState,
    node: wave_dom::NodeId,
    url: &str,
    width: u32,
    height: u32,
    loaded: bool,
    failed: bool,
) {
    let image = wave_dom::element::ImageResourceState {
        src: std::sync::Arc::from(url),
        natural_width: width as f32,
        natural_height: height as f32,
        loaded,
        dims_only: false,
        request_id: 0,
        failed,
    };
    let Some(slot) = state.page.doc.replaced_mut(node) else {
        return;
    };
    *slot = Some(Box::new(wave_dom::element::ReplacedData::Image(image)));
    state.page.doc.mark_node_dirty(node, false, true);
    state.page.doc.mark_damage(
        wave_dom::Damage::CONSTRUCT_BOX | wave_dom::Damage::LAYOUT | wave_dom::Damage::PAINT,
    );
    state.page.layout_dirty = true;
}

fn mark_unloaded_images_failed(state: &mut WaveWindState) {
    let root = state.page.document_root();
    let images = state.page.get_elements_by_tag_name(root, "img");
    let mut changed = false;
    for node in images {
        let needs_fix = match state.page.doc.element(node).and_then(|el| el.replaced()) {
            None => true,
            Some(wave_dom::element::ReplacedData::Image(image)) => {
                !image.loaded && !image.failed && image.natural_width <= 0.0
            }
            Some(_) => false,
        };
        if !needs_fix {
            continue;
        }
        let src = state
            .page
            .get_attribute(node, &markup5ever::LocalName::from("src"))
            .map(|(_, value)| value.to_owned())
            .filter(|value| !value.trim().is_empty());
        let Some(src) = src else { continue };
        let lazy = state
            .page
            .get_attribute(node, &markup5ever::LocalName::from("loading"))
            .is_some_and(|(_, value)| value.eq_ignore_ascii_case("lazy"));
        if lazy {
            continue;
        }
        let Some(slot) = state.page.doc.replaced_mut(node) else {
            continue;
        };
        *slot = Some(Box::new(wave_dom::element::ReplacedData::Image(
            wave_dom::element::ImageResourceState {
                src: std::sync::Arc::from(src.as_str()),
                natural_width: 16.0,
                natural_height: 16.0,
                loaded: false,
                dims_only: false,
                request_id: 0,
                failed: true,
            },
        )));
        state.page.doc.mark_node_dirty(node, false, true);
        state.page.doc.mark_damage(
            wave_dom::Damage::CONSTRUCT_BOX | wave_dom::Damage::LAYOUT | wave_dom::Damage::PAINT,
        );
        changed = true;
    }
    if changed {
        state.page.layout_dirty = true;
    }
}

fn storage_ops_json(ops: &[StorageEventOp]) -> Json {
    let items = ops
        .iter()
        .map(|op| match op {
            StorageEventOp::Set { key, value } => json_obj(vec![
                ("op", Json::String("set".to_owned())),
                ("key", Json::String(key.clone())),
                ("value", Json::String(value.clone())),
            ]),
            StorageEventOp::Remove { key } => json_obj(vec![
                ("op", Json::String("remove".to_owned())),
                ("key", Json::String(key.clone())),
            ]),
            StorageEventOp::Clear => json_obj(vec![("op", Json::String("clear".to_owned()))]),
        })
        .collect::<Vec<_>>();
    Json::Array(items)
}

fn drain_storage_events_json(state: &mut WaveWindState) -> Vec<Json> {
    let records = std::mem::take(&mut state.storage_events);
    let mut local_ops = Vec::new();
    let mut session_ops = Vec::new();
    for record in records {
        if record.is_session {
            session_ops.push(record.op);
        } else {
            local_ops.push(record.op);
        }
    }
    let mut out = Vec::new();
    if !local_ops.is_empty() {
        state.local_storage_seq += 1;
        let seq = state.local_storage_seq;
        out.push(json_obj(vec![
            ("area", Json::String("local".to_owned())),
            ("ops", storage_ops_json(&local_ops)),
            ("seq", Json::Number(seq as f64)),
        ]));
    }
    if !session_ops.is_empty() {
        state.session_storage_seq += 1;
        let seq = state.session_storage_seq;
        out.push(json_obj(vec![
            ("area", Json::String("session".to_owned())),
            ("ops", storage_ops_json(&session_ops)),
            ("seq", Json::Number(seq as f64)),
        ]));
    }
    out
}

fn script_loads_json(engine: &mut crate::WaveWindEngine) -> Vec<Json> {
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let pending = state.borrow().pending_script_loads.clone();
    let nonce_atom = vm.intern("__ks_nonce");
    let mut out = Vec::with_capacity(pending.len());
    for load in pending {
        let (cross_origin, nonce_attr, integrity, reflector) = {
            let s = state.borrow();
            let attr = |name: &str| -> String {
                wave_dom::NodeId::from_raw(load.node_raw)
                    .and_then(|node| {
                        s.page
                            .get_attribute(node, &markup5ever::LocalName::from(name))
                    })
                    .map(|(_, value)| value.to_owned())
                    .unwrap_or_default()
            };
            let reflector =
                wave_dom::NodeId::from_raw(load.node_raw).and_then(|node| s.reflectors.get(node));
            (
                attr("crossorigin").trim().to_ascii_lowercase(),
                attr("nonce"),
                attr("integrity"),
                reflector,
            )
        };
        let internal = reflector.and_then(|obj| {
            let value = get_property(vm, &mut host, Value::from_object(obj), nonce_atom).ok()?;
            if value.is_undefined() {
                return None;
            }
            Some(with_js_str(vm, value, |text| text.to_owned()))
        });
        out.push(json_obj(vec![
            ("id", Json::Number(f64::from(load.id))),
            ("url", Json::String(load.url)),
            ("isModule", Json::Bool(load.is_module)),
            ("crossOrigin", Json::String(cross_origin)),
            ("nonce", Json::String(internal.unwrap_or(nonce_attr))),
            ("integrity", Json::String(integrity)),
            ("runtimeInserted", Json::Bool(load.runtime_inserted)),
        ]));
    }
    out
}

fn cdp_drain_host_events(engine: &mut crate::WaveWindEngine, _params: &Json) -> CdpResult {
    {
        let state = Rc::clone(&engine.state);
        let mut host = WaveWindHost::new(Rc::clone(&state));
        let _guard = StateGuard::enter(&state);
        super::runtime::flush_pending_resources(engine, &mut host);
    }
    register_document_iframes(engine);
    let script_load_json = script_loads_json(engine);
    let mut s = engine.state.borrow_mut();
    mark_unloaded_images_failed(&mut s);
    let storage_json = drain_storage_events_json(&mut s);
    let console = std::mem::take(&mut s.console_entries);
    let cookie_writes = std::mem::take(&mut s.cookie_writes);
    let bindings = std::mem::take(&mut s.binding_calls);
    let navs = std::mem::take(&mut s.same_doc_navigations);
    let traversals = std::mem::take(&mut s.pending_history_traversals);
    let errors = std::mem::take(&mut s.errors);
    let worker_events = std::mem::take(&mut s.worker_events);
    let document_reopened = std::mem::take(&mut s.document_reopened);
    let current_url = s.url.to_string();
    let mut pending_json = Vec::new();
    for pending in &mut s.pending_fetches {
        if pending.emitted {
            continue;
        }
        pending.emitted = true;
        pending_json.push(json_obj(vec![
            ("id", Json::Number(f64::from(pending.id))),
            ("url", Json::String(pending.url.clone())),
            ("method", Json::String(pending.method.clone())),
            ("headers", json_pairs(&pending.headers)),
            ("bodyBase64", Json::String(base64_encode(&pending.body))),
        ]));
    }
    let mut xhr_json = Vec::new();
    for pending in &mut s.pending_xhrs {
        if pending.emitted {
            continue;
        }
        pending.emitted = true;
        xhr_json.push(json_obj(vec![
            ("id", Json::Number(f64::from(pending.id))),
            ("url", Json::String(pending.url.clone())),
            ("method", Json::String(pending.method.clone())),
            ("headers", json_pairs(&pending.headers)),
            ("bodyBase64", Json::String(base64_encode(&pending.body))),
        ]));
    }
    let mut crypto_json = Vec::new();
    for pending in &mut s.pending_crypto {
        if pending.emitted {
            continue;
        }
        pending.emitted = true;
        let args = super::json::parse_json(&pending.args_json).unwrap_or(Json::Array(Vec::new()));
        crypto_json.push(json_obj(vec![
            ("id", Json::Number(f64::from(pending.id))),
            ("op", Json::String(pending.op.clone())),
            ("args", args),
        ]));
    }
    let ws_events = std::mem::take(&mut s.ws_events);
    let mut ws_json = Vec::with_capacity(ws_events.len());
    for event in ws_events {
        match event {
            WsOutboundEvent::Open { id, url, protocols } => {
                let protocols = Json::Array(protocols.into_iter().map(Json::String).collect());
                ws_json.push(json_obj(vec![
                    ("kind", Json::String("open".to_owned())),
                    ("id", Json::Number(f64::from(id))),
                    ("url", Json::String(url)),
                    ("protocols", protocols),
                ]));
            }
            WsOutboundEvent::Send { id, text, data } => {
                if let Some(conn) = s.ws_connections.get_mut(&id) {
                    conn.buffered = 0;
                }
                let mut fields = vec![
                    ("kind", Json::String("send".to_owned())),
                    ("id", Json::Number(f64::from(id))),
                ];
                if let Some(text) = text {
                    fields.push(("text", Json::String(text)));
                } else if let Some(data) = data {
                    fields.push(("dataBase64", Json::String(base64_encode(&data))));
                }
                ws_json.push(json_obj(fields));
            }
            WsOutboundEvent::Close { id, code, reason } => {
                ws_json.push(json_obj(vec![
                    ("kind", Json::String("close".to_owned())),
                    ("id", Json::Number(f64::from(id))),
                    ("code", Json::Number(f64::from(code))),
                    ("reason", Json::String(reason)),
                ]));
            }
        }
    }
    let style_load_json: Vec<Json> = {
        let loads: Vec<(u32, u32, String)> = s
            .pending_style_loads
            .iter()
            .map(|load| (load.id, load.node_raw, load.url.clone()))
            .collect();
        loads
            .into_iter()
            .map(|(id, node_raw, url)| {
                let attr = |name: &str| -> String {
                    wave_dom::NodeId::from_raw(node_raw)
                        .and_then(|node| {
                            s.page
                                .get_attribute(node, &markup5ever::LocalName::from(name))
                        })
                        .map(|(_, value)| value.to_owned())
                        .unwrap_or_default()
                };
                json_obj(vec![
                    ("id", Json::Number(f64::from(id))),
                    ("url", Json::String(url)),
                    ("nonce", Json::String(attr("nonce"))),
                    ("integrity", Json::String(attr("integrity"))),
                    (
                        "crossOrigin",
                        Json::String(attr("crossorigin").trim().to_ascii_lowercase()),
                    ),
                ])
            })
            .collect()
    };
    let image_load_json: Vec<Json> = {
        let WaveWindState {
            pending_image_loads,
            dispatched_image_loads,
            ..
        } = &mut *s;
        let mut out = Vec::new();
        for load in pending_image_loads.iter() {
            if !dispatched_image_loads.insert(load.id) {
                continue;
            }
            out.push(json_obj(vec![
                ("id", Json::Number(f64::from(load.id))),
                ("nodeId", Json::Number(f64::from(load.node_raw))),
                ("url", Json::String(load.url.clone())),
            ]));
        }
        out
    };
    let worker_json: Vec<Json> = worker_events
        .into_iter()
        .map(|event| match event {
            WorkerOutboundEvent::Create {
                worker_id,
                url,
                module,
            } => json_obj(vec![
                ("kind", Json::String("create".to_owned())),
                ("workerId", Json::Number(f64::from(worker_id))),
                ("url", Json::String(url)),
                ("module", Json::Bool(module)),
            ]),
            WorkerOutboundEvent::PostMessage {
                worker_id,
                data_json,
            } => json_obj(vec![
                ("kind", Json::String("postMessage".to_owned())),
                ("workerId", Json::Number(f64::from(worker_id))),
                ("dataJson", Json::String(data_json)),
            ]),
            WorkerOutboundEvent::Terminate { worker_id } => json_obj(vec![
                ("kind", Json::String("terminate".to_owned())),
                ("workerId", Json::Number(f64::from(worker_id))),
            ]),
        })
        .collect();
    let next_timer = next_timer_json(&s);
    let console_json: Vec<Json> = console
        .into_iter()
        .map(|(level, text)| {
            json_obj(vec![
                ("level", Json::String(level)),
                ("text", Json::String(text)),
            ])
        })
        .collect();
    let cookie_json: Vec<Json> = cookie_writes.into_iter().map(Json::String).collect();
    let binding_json: Vec<Json> = bindings
        .into_iter()
        .map(|(name, payload)| {
            json_obj(vec![
                ("name", Json::String(name)),
                ("payload", Json::String(payload)),
            ])
        })
        .collect();
    let nav_json: Vec<Json> = navs.into_iter().map(same_doc_nav_json).collect();
    let traversal_json: Vec<Json> = traversals
        .into_iter()
        .map(|delta| Json::Number(f64::from(delta)))
        .collect();
    let exception_json: Vec<Json> = errors
        .into_iter()
        .map(|message| exception_entry_json(&current_url, message))
        .collect();
    let frame_json: Vec<Json> = crate::cdp::frames::drain_frame_events()
        .into_iter()
        .map(|event| event.to_json())
        .collect();
    Ok(json_obj(vec![
        ("console", Json::Array(console_json)),
        ("cookieWrites", Json::Array(cookie_json)),
        ("storageEvents", Json::Array(storage_json)),
        ("bindings", Json::Array(binding_json)),
        ("pendingFetches", Json::Array(pending_json)),
        ("pendingXhrs", Json::Array(xhr_json)),
        ("pendingCrypto", Json::Array(crypto_json)),
        ("pendingWsEvents", Json::Array(ws_json)),
        ("pendingScriptLoads", Json::Array(script_load_json)),
        ("pendingStyleLoads", Json::Array(style_load_json)),
        ("pendingImageLoads", Json::Array(image_load_json)),
        ("workerEvents", Json::Array(worker_json)),
        ("frameEvents", Json::Array(frame_json)),
        ("nextTimerMs", next_timer),
        ("sameDocumentNavigations", Json::Array(nav_json)),
        ("historyTraversals", Json::Array(traversal_json)),
        ("exceptions", Json::Array(exception_json)),
        ("documentReopened", Json::Bool(document_reopened)),
    ]))
}

const PUMP_PRESSURE_LIVE_BYTES: usize = 68 * 1024 * 1024;
const PUMP_PRESSURE_ALLOC_STEP: u64 = 30_000;

thread_local! {
    static LAST_PUMP_GC_STATE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

fn maybe_pump_pressure_gc(vm: &mut Vm, host: &mut WaveWindHost) {
    let allocs = vm.heap.alloc_count();
    let gcs = vm.heap.gc_count();
    if crate::rt_alloc_live_bytes() < PUMP_PRESSURE_LIVE_BYTES {
        LAST_PUMP_GC_STATE.set((gcs, allocs));
        return;
    }
    let (prev_gcs, prev_allocs) = LAST_PUMP_GC_STATE.get();
    if gcs != prev_gcs {
        LAST_PUMP_GC_STATE.set((gcs, allocs));
        return;
    }
    if allocs.saturating_sub(prev_allocs) >= PUMP_PRESSURE_ALLOC_STEP {
        let _ = vm.collect_garbage(host);
        LAST_PUMP_GC_STATE.set((vm.heap.gc_count(), vm.heap.alloc_count()));
    }
}

fn cdp_pump_timers(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let advance_ms = opt_f64(params, "advanceMs").unwrap_or(0.0).max(0.0);
    {
        let mut s = engine.state.borrow_mut();
        s.timers.now_ms += advance_ms;
        if advance_ms > 0.0 {
            snap_near_raf_due(&mut s.timers);
        }
    }
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    crate::web_apis::tick_animations();
    let vm = &mut engine.realm.vm;
    let fired = fire_due_timers(vm, &mut host, 64);
    crate::web_apis::tick_animations();
    maybe_pump_pressure_gc(vm, &mut host);
    let next_timer = next_timer_json(&state.borrow());
    Ok(json_obj(vec![
        ("fired", Json::Number(fired as f64)),
        ("nextTimerMs", next_timer),
    ]))
}

fn cdp_seed_runtime(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let seed_hi = params.get("seedHi").and_then(Json::as_u32);
    let seed_lo = params.get("seedLo").and_then(Json::as_u32);
    let date_base_ms = opt_f64(params, "dateBaseMs");
    let mut s = engine.state.borrow_mut();
    if seed_hi.is_some() || seed_lo.is_some() {
        let seed = (u64::from(seed_hi.unwrap_or(0)) << 32) | u64::from(seed_lo.unwrap_or(0));
        let mixed = seed ^ 0x9E37_79B9_7F4A_7C15;
        s.rng_state = if mixed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            mixed
        };
    }
    if let Some(base) = date_base_ms
        && base.is_finite()
        && base > 0.0
    {
        s.date_base_ms = base;
    }
    ok_true()
}

fn cdp_document_base_url(engine: &mut crate::WaveWindEngine, _params: &Json) -> CdpResult {
    let url = engine.state.borrow().page.doc.base_url().to_string();
    Ok(json_obj(vec![("url", Json::String(url))]))
}

fn cdp_sync_cookies(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let cookies = require_str(params, "cookies")?.to_owned();
    engine.state.borrow_mut().cookie = cookies;
    ok_true()
}

fn apply_storage_ops(map: &mut rustc_hash::FxHashMap<String, String>, ops: Option<&Json>) {
    let Some(Json::Array(items)) = ops else {
        return;
    };
    for item in items {
        let Some(kind) = item.get("op").and_then(Json::as_str) else {
            continue;
        };
        match kind {
            "set" => {
                let Some(key) = item.get("key").and_then(Json::as_str) else {
                    continue;
                };
                let value = item.get("value").and_then(Json::as_str).unwrap_or("");
                map.insert(key.to_owned(), value.to_owned());
            }
            "remove" => {
                if let Some(key) = item.get("key").and_then(Json::as_str) {
                    map.remove(key);
                }
            }
            "clear" => map.clear(),
            _ => {}
        }
    }
}

fn cdp_web_storage(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let area = opt_str(params, "area").unwrap_or("local");
    let op = require_str(params, "op")?.to_owned();
    let is_session = area == "session";
    let entries = parse_pairs_param(params.get("entries"));
    let mut s = engine.state.borrow_mut();
    match op.as_str() {
        "seed" => {
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.clear();
            for (key, value) in entries {
                map.insert(key, value);
            }
            s.storage_events
                .retain(|record| record.is_session != is_session);
            if is_session {
                s.session_storage_seq = 0;
            } else {
                s.local_storage_seq = 0;
            }
        }
        "entries" => {
            let seq = if is_session {
                s.session_storage_seq
            } else {
                s.local_storage_seq
            };
            let map = if is_session {
                &s.session_storage
            } else {
                &s.local_storage
            };
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let pairs: Vec<(String, String)> = keys
                .into_iter()
                .map(|key| (key.clone(), map[key].clone()))
                .collect();
            return Ok(json_obj(vec![
                ("seq", Json::Number(seq as f64)),
                ("entries", json_pairs(&pairs)),
            ]));
        }
        "set" => {
            let key = require_str(params, "key")?.to_owned();
            let value = opt_str(params, "value").unwrap_or("").to_owned();
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.insert(key, value);
        }
        "remove" => {
            let key = require_str(params, "key")?;
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.remove(key);
        }
        "clear" => {
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.clear();
        }
        "apply" => {
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            apply_storage_ops(map, params.get("ops"));
        }
        "flush" => {}
        _ => {
            return Err(CdpError::new(
                -32602,
                format!("Unknown webStorage op: {op}"),
            ));
        }
    }
    let seq = if is_session {
        s.session_storage_seq
    } else {
        s.local_storage_seq
    };
    Ok(json_obj(vec![("seq", Json::Number(seq as f64))]))
}

fn cdp_install_bindings(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let names: Vec<String> = match params.get("names") {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    install_binding_functions(vm, &mut host, &state, &names);
    ok_true()
}

fn history_seed_script(history: &Json) -> String {
    let entries = history
        .get("entries")
        .cloned()
        .unwrap_or(Json::Array(Vec::new()));
    let index = history.get("index").and_then(Json::as_u32).unwrap_or(0);
    let before = history.get("before").and_then(Json::as_u32).unwrap_or(0);
    let after = history.get("after").and_then(Json::as_u32).unwrap_or(0);
    format!(
        "if (typeof __ksSeedHistory === 'function') __ksSeedHistory({}, {}, {}, {});",
        entries.to_json_string(),
        index,
        before,
        after
    )
}

fn cdp_set_init_scripts(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let scripts: Vec<String> = match params.get("scripts") {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    let user_agent = opt_str(params, "userAgent").map(str::to_owned);
    let referrer = opt_str(params, "referrer").map(str::to_owned);
    let history = params.get("history");
    let mut s = engine.state.borrow_mut();
    s.init_scripts = scripts;
    s.history_before = 0;
    s.history_after = 0;
    s.history_length_override = None;
    s.same_doc_navigations.clear();
    s.pending_history_traversals.clear();
    s.pending_script_loads.clear();
    s.pending_style_loads.clear();
    s.pending_image_loads.clear();
    s.dispatched_image_loads.clear();
    s.pending_style_hrefs.clear();
    s.handled_style_nodes.clear();
    s.pending_scripts.clear();
    s.pending_links.clear();
    if let Some(history) = history {
        s.init_scripts.push(history_seed_script(history));
    }
    if let Some(ua) = user_agent {
        s.user_agent = ua;
    }
    if let Some(refer) = referrer {
        s.referrer = refer;
    }
    ok_true()
}
