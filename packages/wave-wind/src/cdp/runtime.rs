// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime CDP handlers and GC-rooted `RemoteObject` handle store.

use std::rc::Rc;

use wind::heap::{ObjHeader, ObjectKind, PromiseState, SlabClass};
use wind::value::Value;
use wind::vm::{
    Vm, delete_property, get_own_property_desc, get_property, is_callable, own_enumerable_keys,
    set_property,
};

use crate::state::{StateGuard, WaveWindHost, WaveWindState, make_js_array};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveElement, WaveNode};

use super::dispatch::{opt_bool, opt_str, require_str};
use super::json::{CdpError, CdpResult, Json, json_obj, parse_json};

const STORE_GLOBAL: &str = "__ks_cdp_objs";
const STORE_NEXT: &str = "__next";
const STORE_PREFIX: &str = "obj:";

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .unwrap_or(Value::UNDEFINED)
}

fn new_plain_object(vm: &mut Vm) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let id = vm.heap.alloc_object(SlabClass::Class2, header);
    Value::from_object(id)
}

fn ensure_store(vm: &mut Vm) -> Value {
    let atom = vm.intern(STORE_GLOBAL);
    if let Some(binding) = vm.global_binding(atom)
        && binding.value.is_object()
    {
        return binding.value;
    }
    let store = new_plain_object(vm);
    vm.declare_global(atom, store, true);
    store
}

fn lookup_store(vm: &mut Vm) -> Option<Value> {
    let atom = vm.intern(STORE_GLOBAL);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .filter(|value| (*value).is_object())
}

pub(super) fn store_remote_object(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> String {
    vm.with_rooted([val], |vm| {
        let store = ensure_store(vm);
        vm.root_temp(store);
        let next_atom = vm.intern(STORE_NEXT);
        let next = get_property(vm, &mut *host, store, next_atom)
            .ok()
            .and_then(|value| value.as_f64())
            .map(|value| value.trunc() as u32)
            .filter(|value| *value >= 1)
            .unwrap_or(1);
        let id = format!("{STORE_PREFIX}{next}");
        let key = vm.intern(&id);
        let _ = set_property(vm, &mut *host, store, key, val, false);
        let _ = set_property(
            vm,
            &mut *host,
            store,
            next_atom,
            Value::from_u32(next.saturating_add(1)),
            false,
        );
        id
    })
}

pub(super) fn lookup_remote_object(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    id: &str,
) -> Option<Value> {
    let store = lookup_store(vm)?;
    let atom = vm.intern(id);
    let value = get_property(vm, &mut *host, store, atom).ok()?;
    if value.is_undefined() {
        None
    } else {
        Some(value)
    }
}

pub(super) fn release_remote_object(vm: &mut Vm, host: &mut WaveWindHost, id: &str) {
    let Some(store) = lookup_store(vm) else {
        return;
    };
    let atom = vm.intern(id);
    let _ = delete_property(vm, &mut *host, store, atom);
}

pub(super) fn format_remote_object(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    return_by_value: bool,
) -> Json {
    vm.with_rooted([val], |vm| {
        format_remote_object_inner(vm, &mut *host, val, return_by_value)
    })
}

fn format_remote_object_inner(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    return_by_value: bool,
) -> Json {
    if val.is_undefined() {
        return json_obj(vec![("type", Json::String("undefined".to_owned()))]);
    }
    if val.is_null() {
        return json_obj(vec![
            ("type", Json::String("object".to_owned())),
            ("subtype", Json::String("null".to_owned())),
            ("value", Json::Null),
        ]);
    }
    if let Some(value) = val.as_bool() {
        return json_obj(vec![
            ("type", Json::String("boolean".to_owned())),
            ("value", Json::Bool(value)),
        ]);
    }
    if let Some(value) = val.as_f64() {
        return number_remote(value);
    }
    if val.is_string() {
        let text = with_js_str(vm, val, |text| text.to_owned());
        return json_obj(vec![
            ("type", Json::String("string".to_owned())),
            ("value", Json::String(text)),
        ]);
    }
    if val.is_bigint() {
        let text = format!("{}n", js_to_string(vm, host, val));
        return json_obj(vec![
            ("type", Json::String("bigint".to_owned())),
            ("unserializableValue", Json::String(text.clone())),
            ("description", Json::String(text)),
        ]);
    }
    if val.is_symbol() {
        let text = js_to_string(vm, host, val);
        return json_obj(vec![
            ("type", Json::String("symbol".to_owned())),
            ("description", Json::String(text)),
        ]);
    }
    object_remote(vm, host, val, return_by_value)
}

fn number_remote(value: f64) -> Json {
    if value.is_nan() {
        return unserializable_number("NaN");
    }
    if value == f64::INFINITY {
        return unserializable_number("Infinity");
    }
    if value == f64::NEG_INFINITY {
        return unserializable_number("-Infinity");
    }
    if value == 0.0 && value.is_sign_negative() {
        return unserializable_number("-0");
    }
    json_obj(vec![
        ("type", Json::String("number".to_owned())),
        ("value", Json::Number(value)),
    ])
}

fn unserializable_number(text: &str) -> Json {
    json_obj(vec![
        ("type", Json::String("number".to_owned())),
        ("unserializableValue", Json::String(text.to_owned())),
        ("description", Json::String(text.to_owned())),
    ])
}

struct ObjectMeta {
    subtype: Option<&'static str>,
    class_name: String,
    description: String,
}

fn kind_meta(subtype: Option<&'static str>, name: &str) -> ObjectMeta {
    ObjectMeta {
        subtype,
        class_name: name.to_owned(),
        description: name.to_owned(),
    }
}

fn object_meta(vm: &mut Vm, host: &mut WaveWindHost, val: Value, callable: bool) -> ObjectMeta {
    if callable {
        return kind_meta(None, "Function");
    }
    if let Some(node) = WaveWindState::unwrap_node(&*vm, val) {
        let (class_name, description) = node_meta(host, node);
        return ObjectMeta {
            subtype: Some("node"),
            class_name,
            description,
        };
    }
    let Some(id) = val.as_object() else {
        return kind_meta(None, "Object");
    };
    match vm.heap.kind_of(id) {
        ObjectKind::Array => array_meta(vm, host, val),
        ObjectKind::Date => kind_meta(Some("date"), "Date"),
        ObjectKind::RegExp => kind_meta(Some("regexp"), "RegExp"),
        ObjectKind::Map => kind_meta(Some("map"), "Map"),
        ObjectKind::Set => kind_meta(Some("set"), "Set"),
        ObjectKind::Promise => kind_meta(Some("promise"), "Promise"),
        _ => kind_meta(None, "Object"),
    }
}

fn array_meta(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> ObjectMeta {
    let length = get_property(vm, &mut *host, val, wind::Atom::LENGTH)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|value| value.trunc() as i64)
        .unwrap_or(0);
    ObjectMeta {
        subtype: Some("array"),
        class_name: "Array".to_owned(),
        description: format!("Array({length})"),
    }
}

fn node_meta(host: &WaveWindHost, node: wave_dom::NodeId) -> (String, String) {
    let state = host.state.borrow();
    let page = &state.page;
    let node_type = page.node_type(node);
    if node_type == 1 {
        let local = match page.local_name(node) {
            Some(name) => {
                let text: &str = name.as_ref();
                text.to_owned()
            }
            None => String::new(),
        };
        if !local.is_empty() {
            let html = page.namespace(node).is_some_and(|ns| ns.is_html());
            let class_name = if html {
                format!("HTML{}Element", capitalize(&local))
            } else {
                local.clone()
            };
            return (class_name, format!("<{local}>"));
        }
    }
    let name = match node_type {
        3 => "Text",
        8 => "Comment",
        9 => "Document",
        11 => "DocumentFragment",
        _ => "Node",
    };
    (name.to_owned(), name.to_owned())
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn object_remote(vm: &mut Vm, host: &mut WaveWindHost, val: Value, return_by_value: bool) -> Json {
    let callable = is_callable(&*vm, val);
    let meta = object_meta(vm, host, val, callable);
    let mut fields = vec![
        (
            "type",
            Json::String(if callable { "function" } else { "object" }.to_owned()),
        ),
        ("className", Json::String(meta.class_name)),
        ("description", Json::String(meta.description)),
    ];
    if let Some(subtype) = meta.subtype {
        fields.push(("subtype", Json::String(subtype.to_owned())));
    }
    if return_by_value {
        if callable {
            return json_obj(fields);
        }
        match json_stringify(vm, host, val) {
            Ok(Some(text)) => match parse_json(&text) {
                Ok(parsed) => {
                    fields.push(("value", parsed));
                    return json_obj(fields);
                }
                Err(_) => return json_obj(fields),
            },
            Ok(None) => return json_obj(vec![("type", Json::String("undefined".to_owned()))]),
            Err(_) => return json_obj(fields),
        }
    }
    let object_id = store_remote_object(vm, &mut *host, val);
    fields.push(("objectId", Json::String(object_id)));
    json_obj(fields)
}

fn json_stringify(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
) -> Result<Option<String>, String> {
    let json = global_value(vm, "JSON");
    if !json.is_object() {
        return Err("JSON is unavailable".to_owned());
    }
    let atom = vm.intern("stringify");
    let stringify = get_property(vm, &mut *host, json, atom).map_err(|err| format!("{err}"))?;
    if !is_callable(&*vm, stringify) {
        return Err("JSON.stringify is unavailable".to_owned());
    }
    let result = vm
        .call_value(stringify, json, &[val], &mut *host)
        .map_err(|err| format!("{err}"))?;
    if result.is_string() {
        return Ok(Some(with_js_str(vm, result, |text| text.to_owned())));
    }
    Ok(None)
}

fn js_to_string(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> String {
    if val.is_string() || val.is_number() || val.is_bool() || val.is_nullish() {
        return with_js_str(vm, val, |text| text.to_owned());
    }
    let ctor = global_value(vm, "String");
    if is_callable(&*vm, ctor)
        && let Ok(result) = vm.call_value(ctor, Value::UNDEFINED, &[val], &mut *host)
    {
        return with_js_str(vm, result, |text| text.to_owned());
    }
    with_js_str(vm, val, |text| text.to_owned())
}

fn runtime_ok(remote: Json) -> Json {
    json_obj(vec![("result", remote)])
}

fn exception_result(text: &str) -> Json {
    let remote = json_obj(vec![
        ("type", Json::String("object".to_owned())),
        ("subtype", Json::String("error".to_owned())),
        ("className", Json::String("Error".to_owned())),
        ("description", Json::String(text.to_owned())),
    ]);
    let details = json_obj(vec![
        ("text", Json::String(text.to_owned())),
        ("exception", remote.clone()),
    ]);
    json_obj(vec![("result", remote), ("exceptionDetails", details)])
}

fn settle_await(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    value: Value,
    await_promise: bool,
) -> Result<Value, String> {
    if !await_promise {
        return Ok(value);
    }
    for _ in 0..32 {
        match vm.promise_state(value) {
            Some((PromiseState::Fulfilled, result)) => {
                crate::observers::flush_layout_observers(vm, &mut *host);
                let _ =
                    crate::web_apis::drain_timers_and_microtasks(vm, &mut *host, 256, false, 0.0);
                return Ok(result);
            }
            Some((PromiseState::Rejected, reason)) => {
                return Err(js_to_string(vm, host, reason));
            }
            Some((PromiseState::Pending, _)) => {
                let _ = crate::web_apis::drain_timers_and_microtasks(
                    vm, &mut *host, 2048, true, 1000.0,
                );
            }
            None => return Ok(value),
        }
    }
    Err("awaitPromise did not settle in engine".to_owned())
}

fn json_to_value(vm: &mut Vm, host: &mut WaveWindHost, json: &Json) -> Value {
    match json {
        Json::Null => Value::NULL,
        Json::Bool(value) => {
            if *value {
                Value::TRUE
            } else {
                Value::FALSE
            }
        }
        Json::Number(value) => Value::from_number(*value),
        Json::String(value) => intern_js_str(vm, value),
        Json::Array(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let value = json_to_value(vm, host, item);
                vm.root_temp(value);
                values.push(value);
            }
            let array = make_js_array(vm, &mut *host, &values, None);
            vm.root_temp(array);
            array
        }
        Json::Object(entries) => {
            let object = new_plain_object(vm);
            vm.root_temp(object);
            for (key, value) in entries {
                let value = json_to_value(vm, host, value);
                vm.root_temp(value);
                let atom = vm.intern(key);
                let _ = set_property(vm, &mut *host, object, atom, value, false);
            }
            object
        }
    }
}

fn call_argument_value(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    arg: &Json,
) -> Result<Value, CdpError> {
    if let Some(object_id) = arg.get("objectId").and_then(Json::as_str) {
        return lookup_remote_object(vm, host, object_id).ok_or_else(|| {
            CdpError::new(
                -32000,
                format!("Could not find object with given id: {object_id}"),
            )
        });
    }
    if let Some(raw) = arg.get("unserializableValue").and_then(Json::as_str) {
        return unserializable_value(vm, host, raw);
    }
    if let Some(value) = arg.get("value") {
        return Ok(json_to_value(vm, host, value));
    }
    Ok(Value::UNDEFINED)
}

fn unserializable_value(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    raw: &str,
) -> Result<Value, CdpError> {
    let value = match raw {
        "NaN" => Value::from_f64(f64::NAN),
        "Infinity" => Value::from_f64(f64::INFINITY),
        "-Infinity" => Value::from_f64(f64::NEG_INFINITY),
        "-0" => Value::from_f64(-0.0),
        _ if raw.ends_with('n') => vm
            .eval_source(raw, &mut *host)
            .map_err(|err| CdpError::new(-32000, format!("{err}")))?,
        _ => intern_js_str(vm, raw),
    };
    Ok(value)
}

pub(super) fn cdp_runtime_evaluate(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let expression = require_str(params, "expression")?;
    let return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let await_promise = opt_bool(params, "awaitPromise").unwrap_or(false);
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    let value = match vm.eval_source(expression, &mut host) {
        Ok(value) => value,
        Err(err) => return Ok(exception_result(&format!("{err}"))),
    };
    vm.with_rooted([value], |vm| -> CdpResult {
        let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 2048, true, 1000.0);
        match settle_await(vm, &mut host, value, await_promise) {
            Ok(result) => {
                let remote = format_remote_object(vm, &mut host, result, return_by_value);
                Ok(runtime_ok(remote))
            }
            Err(text) => Ok(exception_result(&text)),
        }
    })
}

pub(super) fn cdp_runtime_call_function_on(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let function_declaration = require_str(params, "functionDeclaration")?;
    let return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let await_promise = opt_bool(params, "awaitPromise").unwrap_or(false);
    let object_id = opt_str(params, "objectId");
    let raw_args = match params.get("arguments") {
        Some(Json::Array(items)) => items.as_slice(),
        _ => &[],
    };
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    let wrapped = format!("({function_declaration})");
    let func = match vm.eval_source(&wrapped, &mut host) {
        Ok(value) => value,
        Err(err) => return Ok(exception_result(&format!("{err}"))),
    };
    if !is_callable(&*vm, func) {
        return Ok(exception_result(
            "Function declaration did not evaluate to a function",
        ));
    }
    vm.with_rooted([func], |vm| -> CdpResult {
        let this_val = match object_id {
            Some(id) => match lookup_remote_object(vm, &mut host, id) {
                Some(value) => value,
                None => {
                    return Ok(exception_result(&format!(
                        "Could not find object with given id: {id}"
                    )));
                }
            },
            None => Value::UNDEFINED,
        };
        vm.root_temp(this_val);
        let mut args = Vec::with_capacity(raw_args.len());
        for arg in raw_args {
            match call_argument_value(vm, &mut host, arg) {
                Ok(value) => {
                    vm.root_temp(value);
                    args.push(value);
                }
                Err(err) => return Ok(exception_result(&err.message)),
            }
        }
        let result = match vm.call_value(func, this_val, &args, &mut host) {
            Ok(value) => value,
            Err(err) => return Ok(exception_result(&format!("{err}"))),
        };
        vm.root_temp(result);
        let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 2048, true, 1000.0);
        match settle_await(vm, &mut host, result, await_promise) {
            Ok(value) => {
                let remote = format_remote_object(vm, &mut host, value, return_by_value);
                Ok(runtime_ok(remote))
            }
            Err(text) => Ok(exception_result(&text)),
        }
    })
}

pub(super) fn cdp_runtime_release_object(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    if let Some(object_id) = opt_str(params, "objectId") {
        release_remote_object(vm, &mut host, object_id);
    }
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_runtime_get_properties(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let object_id = require_str(params, "objectId")?;
    let _own_only = opt_bool(params, "ownProperties").unwrap_or(false);
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    let Some(value) = lookup_remote_object(vm, &mut host, object_id) else {
        return Err(CdpError::new(
            -32000,
            format!("Could not find object with given id: {object_id}"),
        ));
    };
    vm.with_rooted([value], |vm| -> CdpResult {
        let keys = own_enumerable_keys(vm, &mut host, value)
            .map_err(|err| CdpError::new(-32000, format!("{err}")))?;
        let names = keys
            .iter()
            .map(|&key| with_js_str(vm, key, |text| text.to_owned()))
            .collect::<Vec<_>>();
        let mut properties = Vec::with_capacity(names.len());
        for name in names {
            let atom = vm.intern(&name);
            let prop_value = get_property(vm, &mut host, value, atom).unwrap_or(Value::UNDEFINED);
            let remote = format_remote_object(vm, &mut host, prop_value, false);
            let key_value = intern_js_str(vm, &name);
            vm.root_temp(key_value);
            let desc = get_own_property_desc(vm, &mut host, value, key_value)
                .ok()
                .flatten();
            let (writable, enumerable, configurable) = match desc {
                Some(desc) => (
                    desc.writable.unwrap_or(true),
                    desc.enumerable.unwrap_or(true),
                    desc.configurable.unwrap_or(true),
                ),
                None => (true, true, true),
            };
            properties.push(json_obj(vec![
                ("name", Json::String(name)),
                ("value", remote),
                ("writable", Json::Bool(writable)),
                ("enumerable", Json::Bool(enumerable)),
                ("configurable", Json::Bool(configurable)),
                ("isOwn", Json::Bool(true)),
            ]));
        }
        Ok(json_obj(vec![
            ("result", Json::Array(properties)),
            ("internalProperties", Json::Array(Vec::new())),
        ]))
    })
}
