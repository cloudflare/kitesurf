// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime CDP handlers and GC-rooted `RemoteObject` handle store.

use std::rc::Rc;

use markup5ever::LocalName;
use url::Url;
use wave_dom::{NodeId, NodeKind};
use wind::heap::{FLAG_ERROR, ObjHeader, ObjectKind, PromiseState, SlabClass};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{
    Vm, delete_property, get_element, get_own_property_desc, get_property, is_callable,
    own_enumerable_keys, own_property_keys, set_property,
};
use wind::{ErrorKind, JsError, PropDesc};

use crate::state::{
    PendingResourceLoad, StateGuard, WaveWindHost, WaveWindState, install_accessor, install_method,
    make_js_array, with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dispatch::{opt_bool, opt_str, require_str};
use super::json::{CdpError, CdpResult, Json, json_obj};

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
        return bool_remote(value);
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

fn bool_remote(value: bool) -> Json {
    json_obj(vec![
        ("type", Json::String("boolean".to_owned())),
        ("value", Json::Bool(value)),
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
        let name = function_name(vm, host, val);
        let description = if name == "anonymous" {
            "function () {}".to_owned()
        } else {
            format!("function {name}() {{}}")
        };
        return ObjectMeta {
            subtype: None,
            class_name: "Function".to_owned(),
            description,
        };
    }
    if let Some(node) = WaveWindState::unwrap_node(&*vm, val) {
        let (class_name, description) = node_meta(host, node);
        return ObjectMeta {
            subtype: Some("node"),
            class_name,
            description,
        };
    }
    if vm.global_object == val.as_object() {
        return kind_meta(None, "Window");
    }
    let Some(id) = val.as_object() else {
        return kind_meta(None, "Object");
    };
    if is_error_value(vm, id) {
        return error_meta(vm, host, val);
    }
    match vm.heap.kind_of(id) {
        ObjectKind::Array => array_meta(vm, host, val),
        ObjectKind::Date => {
            let description = js_to_string(vm, host, val);
            ObjectMeta {
                subtype: Some("date"),
                class_name: "Date".to_owned(),
                description,
            }
        }
        ObjectKind::RegExp => {
            let description = js_to_string(vm, host, val);
            ObjectMeta {
                subtype: Some("regexp"),
                class_name: "RegExp".to_owned(),
                description,
            }
        }
        ObjectKind::Map => collection_meta(vm, host, val, "Map", "map"),
        ObjectKind::Set => collection_meta(vm, host, val, "Set", "set"),
        ObjectKind::WeakMap => kind_meta(Some("weakmap"), "WeakMap"),
        ObjectKind::WeakSet => kind_meta(Some("weakset"), "WeakSet"),
        ObjectKind::WeakRef => kind_meta(None, "WeakRef"),
        ObjectKind::FinalizationRegistry => kind_meta(None, "FinalizationRegistry"),
        ObjectKind::Promise => kind_meta(Some("promise"), "Promise"),
        ObjectKind::Proxy => ObjectMeta {
            subtype: Some("proxy"),
            class_name: "Object".to_owned(),
            description: "Proxy(Object)".to_owned(),
        },
        ObjectKind::TypedArray => typed_array_meta(vm, host, val),
        ObjectKind::ArrayBuffer => kind_meta(None, "ArrayBuffer"),
        ObjectKind::Generator => kind_meta(None, "Generator"),
        ObjectKind::Arguments => kind_meta(None, "Arguments"),
        ObjectKind::BoxedString => kind_meta(None, "String"),
        _ => kind_meta(None, "Object"),
    }
}

fn error_meta(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> ObjectMeta {
    let name = string_property(vm, host, val, "name").unwrap_or_else(|| "Error".to_owned());
    let message = string_property(vm, host, val, "message").unwrap_or_default();
    let description = if message.is_empty() {
        name.clone()
    } else {
        format!("{name}: {message}")
    };
    ObjectMeta {
        subtype: Some("error"),
        class_name: name,
        description,
    }
}

fn string_property(vm: &mut Vm, host: &mut WaveWindHost, val: Value, name: &str) -> Option<String> {
    let atom = vm.intern(name);
    let prop = get_property(vm, host, val, atom).ok()?;
    if !prop.is_string() {
        return None;
    }
    vm.root_temp(prop);
    let text = with_js_str(vm, prop, |s| s.to_owned());
    (!text.is_empty()).then_some(text)
}

fn collection_meta(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    name: &str,
    subtype: &'static str,
) -> ObjectMeta {
    let atom = vm.intern("size");
    let size = get_property(vm, host, val, atom)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|value| value.trunc() as i64);
    let description = match size {
        Some(size) => format!("{name}({size})"),
        None => name.to_owned(),
    };
    ObjectMeta {
        subtype: Some(subtype),
        class_name: name.to_owned(),
        description,
    }
}

fn constructor_name(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> Option<String> {
    let ctor_atom = vm.intern("constructor");
    let ctor = get_property(vm, host, val, ctor_atom).ok()?;
    if !is_callable(&*vm, ctor) {
        return None;
    }
    vm.root_temp(ctor);
    let name_atom = vm.intern("name");
    let name = get_property(vm, host, ctor, name_atom).ok()?;
    if !name.is_string() {
        return None;
    }
    vm.root_temp(name);
    let text = with_js_str(vm, name, |s| s.to_owned());
    (!text.is_empty()).then_some(text)
}

fn typed_array_meta(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> ObjectMeta {
    let name = constructor_name(vm, host, val).unwrap_or_else(|| "TypedArray".to_owned());
    let atom = vm.intern("length");
    let length = get_property(vm, host, val, atom)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|value| value.trunc() as i64)
        .unwrap_or(0);
    ObjectMeta {
        subtype: Some("typedarray"),
        class_name: name.clone(),
        description: format!("{name}({length})"),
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
        let mut seen = Vec::new();
        if let Ok(parsed) = serialize_json_value(vm, &mut *host, val, &mut seen, 0) {
            fields.push(("value", parsed));
        }
        return json_obj(fields);
    }
    let object_id = store_remote_object(vm, &mut *host, val);
    fields.push(("objectId", Json::String(object_id)));
    json_obj(fields)
}

const MAX_SERIALIZE_DEPTH: usize = 512;

fn serialize_json_value(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    seen: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<Json, ()> {
    if depth > MAX_SERIALIZE_DEPTH {
        return Err(());
    }
    if val.is_undefined() || val.is_null() {
        return Ok(Json::Null);
    }
    if let Some(value) = val.as_bool() {
        return Ok(Json::Bool(value));
    }
    if let Some(value) = val.as_f64() {
        return Ok(if value.is_finite() {
            Json::Number(value)
        } else {
            Json::Null
        });
    }
    if val.is_string() {
        return Ok(Json::String(with_js_str(vm, val, |text| text.to_owned())));
    }
    if val.is_bigint() {
        let text = js_to_string(vm, host, val);
        return Ok(json_obj(vec![("__bigint", Json::String(text))]));
    }
    if val.is_symbol() {
        let text = symbol_description(vm, val);
        return Ok(json_obj(vec![("__sym", Json::String(text))]));
    }
    if is_callable(&*vm, val) {
        let name = function_name(vm, host, val);
        return Ok(json_obj(vec![("__fn", Json::String(name))]));
    }
    let Some(id) = val.as_object() else {
        return Ok(Json::Null);
    };
    if seen.contains(&id) {
        return Ok(json_obj(vec![("__circular", Json::Bool(true))]));
    }
    seen.push(id);
    let result = serialize_object(vm, host, val, id, seen, depth);
    seen.pop();
    result
}

fn serialize_object(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    id: ObjectId,
    seen: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<Json, ()> {
    if is_error_value(vm, id) {
        return Ok(error_marker(vm, host, val));
    }
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return serialize_array(vm, host, val, seen, depth);
    }
    if let Some(converted) = call_to_json(vm, host, val) {
        vm.root_temp(converted);
        return serialize_json_value(vm, host, converted, seen, depth + 1);
    }
    let keys = own_enumerable_keys(vm, host, val).map_err(|_| ())?;
    let names: Vec<String> = keys
        .iter()
        .filter(|key| key.is_string())
        .map(|&key| with_js_str(vm, key, |text| text.to_owned()))
        .collect();
    let mut entries = Vec::with_capacity(names.len());
    for name in names {
        let atom = vm.intern(&name);
        let Ok(item) = get_property(vm, host, val, atom) else {
            continue;
        };
        if item.is_undefined() {
            continue;
        }
        vm.root_temp(item);
        let json = serialize_json_value(vm, host, item, seen, depth + 1)?;
        entries.push((name, json));
    }
    Ok(Json::Object(entries))
}

fn serialize_array(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    val: Value,
    seen: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<Json, ()> {
    let len = get_property(vm, host, val, wind::Atom::LENGTH)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|value| value.trunc() as i64)
        .unwrap_or(0)
        .clamp(0, 1_000_000) as usize;
    let mut items = Vec::with_capacity(len.min(1024));
    for index in 0..len {
        let item =
            get_element(vm, host, val, Value::from_i32(index as i32)).unwrap_or(Value::UNDEFINED);
        vm.root_temp(item);
        items.push(serialize_json_value(vm, host, item, seen, depth + 1)?);
    }
    Ok(Json::Array(items))
}

fn call_to_json(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> Option<Value> {
    let atom = vm.intern("toJSON");
    let func = get_property(vm, host, val, atom).ok()?;
    if !is_callable(&*vm, func) {
        return None;
    }
    vm.root_temp(func);
    vm.call_value(func, val, &[], host).ok()
}

fn function_name(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> String {
    let atom = vm.intern("name");
    let Ok(name) = get_property(vm, host, val, atom) else {
        return "anonymous".to_owned();
    };
    if !name.is_string() {
        return "anonymous".to_owned();
    }
    vm.root_temp(name);
    let text = with_js_str(vm, name, |value| value.to_owned());
    if text.is_empty() {
        "anonymous".to_owned()
    } else {
        text
    }
}

fn symbol_description(vm: &Vm, val: Value) -> String {
    let Some(id) = val.as_symbol() else {
        return String::new();
    };
    vm.heap
        .symbol(id)
        .and_then(|data| data.description)
        .map(|id| vm.heap.strings.to_rust_string_lossy(id))
        .unwrap_or_default()
}

fn is_error_value(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return false;
    }
    if header.flags & FLAG_ERROR != 0 {
        return true;
    }
    let Some(target) = vm.intrinsics.error_proto else {
        return false;
    };
    let mut cursor = header.proto;
    while let Some(current) = cursor {
        if current == target {
            return true;
        }
        let header = vm.heap.header(current);
        if header.kind == ObjectKind::Proxy {
            break;
        }
        cursor = header.proto;
    }
    false
}

fn error_marker(vm: &mut Vm, host: &mut WaveWindHost, val: Value) -> Json {
    let mut entries = Vec::new();
    for name in ["name", "message", "stack"] {
        let atom = vm.intern(name);
        let Ok(prop) = get_property(vm, host, val, atom) else {
            continue;
        };
        if prop.is_undefined() {
            continue;
        }
        vm.root_temp(prop);
        let text = js_to_string(vm, host, prop);
        entries.push((name.to_owned(), Json::String(text)));
    }
    json_obj(vec![("__err", Json::Object(entries))])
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

const UNCAUGHT_PREFIX: &str = "uncaught exception: ";

fn exception_response(text: String, remote: Json) -> Json {
    let details = json_obj(vec![
        ("text", Json::String(text)),
        ("exception", remote.clone()),
    ]);
    json_obj(vec![("result", remote), ("exceptionDetails", details)])
}

fn exception_result(text: &str) -> Json {
    let remote = json_obj(vec![
        ("type", Json::String("object".to_owned())),
        ("subtype", Json::String("error".to_owned())),
        ("className", Json::String("Error".to_owned())),
        ("description", Json::String(text.to_owned())),
    ]);
    exception_response(text.to_owned(), remote)
}

fn exception_from_error(vm: &mut Vm, err: &JsError) -> Json {
    let thrown = wind::module::runtime::take_thrown_value(vm, err);
    let message = err.message.as_str();
    if let Some((text, remote)) = primitive_exception(message) {
        return exception_response(text, remote);
    }
    let is_thrown_string = thrown.is_some_and(Value::is_string);
    if is_thrown_string || (thrown.is_none() && err.kind == ErrorKind::Error && err.stack.is_none())
    {
        let remote = json_obj(vec![
            ("type", Json::String("string".to_owned())),
            ("value", Json::String(message.to_owned())),
        ]);
        return exception_response(message.to_owned(), remote);
    }
    let text = format!("{err}");
    let remote = json_obj(vec![
        ("type", Json::String("object".to_owned())),
        ("subtype", Json::String("error".to_owned())),
        ("className", Json::String(kind_name(err.kind).to_owned())),
        ("description", Json::String(text.clone())),
    ]);
    exception_response(text, remote)
}

fn primitive_exception(message: &str) -> Option<(String, Json)> {
    let rest = message.strip_prefix(UNCAUGHT_PREFIX)?;
    let (text, remote) = match rest {
        "null" => (
            "null".to_owned(),
            json_obj(vec![
                ("type", Json::String("object".to_owned())),
                ("subtype", Json::String("null".to_owned())),
                ("value", Json::Null),
            ]),
        ),
        "undefined" => (
            "undefined".to_owned(),
            json_obj(vec![("type", Json::String("undefined".to_owned()))]),
        ),
        "bool(true)" => ("true".to_owned(), bool_remote(true)),
        "bool(false)" => ("false".to_owned(), bool_remote(false)),
        _ => numeric_primitive(rest).or_else(|| other_primitive(rest))?,
    };
    Some((text, remote))
}

fn numeric_primitive(rest: &str) -> Option<(String, Json)> {
    if let Some(inner) = rest
        .strip_prefix("i32(")
        .and_then(|text| text.strip_suffix(')'))
    {
        let value = inner.parse::<i32>().ok()?;
        return Some((inner.to_owned(), number_remote(f64::from(value))));
    }
    let inner = rest
        .strip_prefix("f64(")
        .and_then(|text| text.strip_suffix(')'))?;
    let value = match inner {
        "NaN" => f64::NAN,
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        "-0" => -0.0,
        _ => inner.parse::<f64>().ok()?,
    };
    let text = match inner {
        "inf" => "Infinity".to_owned(),
        "-inf" => "-Infinity".to_owned(),
        _ => inner.to_owned(),
    };
    Some((text, number_remote(value)))
}

fn other_primitive(rest: &str) -> Option<(String, Json)> {
    if let Some(inner) = rest
        .strip_prefix("bigint(")
        .and_then(|text| text.strip_suffix(')'))
    {
        let remote = json_obj(vec![
            ("type", Json::String("bigint".to_owned())),
            ("description", Json::String(inner.to_owned())),
        ]);
        return Some((inner.to_owned(), remote));
    }
    if rest.starts_with("object(") || rest.starts_with("string(") || rest.starts_with("symbol(") {
        let remote = json_obj(vec![
            ("type", Json::String("object".to_owned())),
            ("description", Json::String(rest.to_owned())),
        ]);
        return Some((rest.to_owned(), remote));
    }
    None
}

fn kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
        ErrorKind::InternalError => "InternalError",
    }
}

enum AwaitFailure {
    Rejected(Value),
    Text(String),
}

fn settle_await(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    value: Value,
    await_promise: bool,
) -> Result<Value, AwaitFailure> {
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
                return Err(AwaitFailure::Rejected(reason));
            }
            Some((PromiseState::Pending, _)) => {
                let _ = crate::web_apis::drain_timers_and_microtasks(
                    vm, &mut *host, 2048, true, 1000.0,
                );
            }
            None => return Ok(value),
        }
    }
    Err(AwaitFailure::Text(
        "awaitPromise did not settle in engine".to_owned(),
    ))
}

fn await_exception(vm: &mut Vm, host: &mut WaveWindHost, failure: AwaitFailure) -> Json {
    match failure {
        AwaitFailure::Rejected(reason) => {
            let remote = format_remote_object(vm, host, reason, false);
            let text = js_to_string(vm, host, reason);
            exception_response(text, remote)
        }
        AwaitFailure::Text(text) => exception_result(&text),
    }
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

const LARGE_DYNAMIC_SCRIPT_BYTES: usize = 64 * 1024;
const MAX_RESOURCE_FLUSH_ROUNDS: usize = 16;

struct ScriptNodeInfo {
    nomodule: bool,
    script_type: String,
    src: Option<String>,
    inline: String,
    nonce: Option<String>,
}

struct ScriptDirective {
    sources: Vec<String>,
    text: String,
}

pub(super) fn dispatch_node_event(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
) {
    let target_val = engine
        .state
        .borrow_mut()
        .wrap_node(&mut engine.realm.vm, node);
    let event = crate::web_apis::create_event_obj(
        &mut engine.realm.vm,
        host,
        "Event",
        event_type,
        false,
        false,
    );
    let _ = crate::dom_bindings::dispatch_event_on(
        &mut engine.realm.vm,
        host,
        crate::events::TargetKey::Node(node),
        target_val,
        event,
    );
}

pub(super) fn drain_script_jobs(engine: &mut crate::WaveWindEngine, host: &mut WaveWindHost) {
    let _ = crate::web_apis::drain_timers_and_microtasks(
        &mut engine.realm.vm,
        host,
        128,
        false,
        crate::web_apis::MAX_TIMER_ADVANCE_MS,
    );
}

fn push_console_error(engine: &mut crate::WaveWindEngine, message: String) {
    let mut s = engine.state.borrow_mut();
    s.console_logs.push(message.clone());
    s.console_entries.push(("error".to_owned(), message));
}

pub(super) fn execute_dynamic_script(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
    code: &str,
    name: &str,
) {
    let large = code.len() >= LARGE_DYNAMIC_SCRIPT_BYTES;
    engine.state.borrow_mut().current_script = Some(node);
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
    drain_script_jobs(engine, host);
    if large {
        let _ = engine.realm.vm.collect_garbage(host);
    }
}

fn dispatch_script_event(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
) {
    dispatch_node_event(engine, host, node, event_type);
    drain_script_jobs(engine, host);
}

fn document_csp_policies(page: &WavePage) -> Vec<String> {
    let root = page.document_root();
    let mut policies = Vec::new();
    for node in page.get_elements_by_tag_name(root, "meta") {
        let equiv = page
            .get_attribute(node, &LocalName::from("http-equiv"))
            .map(|(_, value)| value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if equiv != "content-security-policy" {
            continue;
        }
        if let Some((_, content)) = page.get_attribute(node, &LocalName::from("content")) {
            policies.push(content.to_owned());
        }
    }
    policies
}

fn script_directive(policy: &str) -> Option<ScriptDirective> {
    let mut best: Option<(u8, ScriptDirective)> = None;
    for part in policy.split(';') {
        let mut tokens = part.split_ascii_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        let rank = match name.to_ascii_lowercase().as_str() {
            "script-src-elem" => 3,
            "script-src" => 2,
            "default-src" => 1,
            _ => continue,
        };
        let sources = tokens.map(|token| token.to_ascii_lowercase()).collect();
        let directive = ScriptDirective {
            sources,
            text: part.trim().to_owned(),
        };
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, directive));
        }
    }
    best.map(|(_, directive)| directive)
}

fn csp_source_allows_url(source: &str, url: &Url, doc_origin: &str) -> bool {
    if source == "'self'" {
        return url.origin().ascii_serialization() == doc_origin;
    }
    if source == "*" {
        return matches!(url.scheme(), "http" | "https");
    }
    if source == "'none'" {
        return false;
    }
    if let Some(scheme) = source.strip_suffix(':') {
        return url.scheme().eq_ignore_ascii_case(scheme);
    }
    if let Ok(parsed) = Url::parse(source) {
        return url.origin() == parsed.origin();
    }
    let host = source.trim_start_matches("*.");
    url.host_str()
        .is_some_and(|value| value.eq_ignore_ascii_case(host))
}

fn csp_allows_inline(directive: &ScriptDirective, nonce: Option<&str>) -> bool {
    for source in &directive.sources {
        if source == "'unsafe-inline'" {
            return true;
        }
        if let Some(nonce) = nonce
            && source.eq_ignore_ascii_case(&format!("'nonce-{nonce}'"))
        {
            return true;
        }
    }
    false
}

fn script_csp_violation(
    engine: &crate::WaveWindEngine,
    _node: NodeId,
    nonce: Option<&str>,
    url: Option<&str>,
) -> Option<String> {
    let s = engine.state.borrow();
    let policies = document_csp_policies(&s.page);
    if policies.is_empty() {
        return None;
    }
    let doc_origin = s.url.origin().ascii_serialization();
    let parsed_url = url.and_then(|raw| Url::parse(raw).ok());
    for policy in policies {
        let Some(directive) = script_directive(&policy) else {
            continue;
        };
        let allowed = match url {
            None => csp_allows_inline(&directive, nonce),
            Some(_) => parsed_url.as_ref().is_some_and(|parsed| {
                directive
                    .sources
                    .iter()
                    .any(|source| csp_source_allows_url(source, parsed, &doc_origin))
            }),
        };
        if allowed {
            continue;
        }
        return Some(match url {
            None => format!(
                "Refused to execute inline script because it violates the following Content Security Policy directive: \"{}\". Either the 'unsafe-inline' keyword, a hash, or a nonce is required to enable inline execution.",
                directive.text
            ),
            Some(raw) => format!(
                "Refused to load the script '{raw}' because it violates the following Content Security Policy directive: \"{}\".",
                directive.text
            ),
        });
    }
    None
}

fn script_node_info(page: &WavePage, node: NodeId) -> Option<ScriptNodeInfo> {
    if page.doc.links(node).map(|link| link.kind) != Some(NodeKind::Element) {
        return None;
    }
    if page.local_name(node).map(|name| name.as_ref()) != Some("script") {
        return None;
    }
    let nomodule = page.has_attribute(node, &LocalName::from("nomodule"));
    let script_type = page
        .get_attribute(node, &LocalName::from("type"))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let src = page
        .get_attribute(node, &LocalName::from("src"))
        .map(|(_, value)| value.to_owned());
    let inline = if src.is_none() {
        page.text_content(node)
    } else {
        String::new()
    };
    let nonce = page
        .get_attribute(node, &LocalName::from("nonce"))
        .map(|(_, value)| value.to_owned());
    Some(ScriptNodeInfo {
        nomodule,
        script_type,
        src,
        inline,
        nonce,
    })
}

fn is_js_script_type(script_type: &str) -> bool {
    script_type.is_empty()
        || matches!(
            script_type,
            "text/javascript"
                | "application/javascript"
                | "application/ecmascript"
                | "text/ecmascript"
                | "module"
        )
}

fn process_external_script(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
    src: &str,
    info: &ScriptNodeInfo,
) {
    let resolved = {
        let s = engine.state.borrow();
        s.resolve_url(src)
            .map(|url| url.to_string())
            .unwrap_or_else(|| src.to_owned())
    };
    if let Some(message) =
        script_csp_violation(engine, node, info.nonce.as_deref(), Some(&resolved))
    {
        push_console_error(engine, message);
        dispatch_script_event(engine, host, node, "error");
        return;
    }
    let fetched = engine
        .state
        .borrow_mut()
        .take_script_or_stylesheet("GET", src);
    if let Some(response) = fetched {
        let status = response.status;
        let code = match String::from_utf8(response.body) {
            Ok(code) if status < 400 => code,
            _ => {
                dispatch_script_event(engine, host, node, "error");
                return;
            }
        };
        execute_dynamic_script(engine, host, node, &code, &resolved);
        dispatch_script_event(engine, host, node, "load");
        return;
    }
    if !engine.state.borrow().async_fetch_enabled {
        dispatch_script_event(engine, host, node, "error");
        return;
    }
    let mut s = engine.state.borrow_mut();
    if s.pending_script_loads
        .iter()
        .any(|load| load.node_raw == node.raw())
    {
        return;
    }
    let id = s.next_resource_load_id + 1;
    s.next_resource_load_id = id;
    s.pending_script_loads.push(PendingResourceLoad {
        id,
        node_raw: node.raw(),
        url: resolved,
        is_module: info.script_type == "module",
    });
}

fn process_inline_script(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
    info: &ScriptNodeInfo,
) {
    if let Some(message) = script_csp_violation(engine, node, info.nonce.as_deref(), None) {
        push_console_error(engine, message);
        dispatch_script_event(engine, host, node, "error");
        return;
    }
    if !info.inline.trim().is_empty() {
        let name = engine.state.borrow().url.to_string();
        execute_dynamic_script(engine, host, node, &info.inline, &name);
    }
    dispatch_script_event(engine, host, node, "load");
}

fn process_pending_script(
    engine: &mut crate::WaveWindEngine,
    host: &mut WaveWindHost,
    node: NodeId,
) {
    let info = {
        let s = engine.state.borrow();
        match script_node_info(&s.page, node) {
            Some(info) => info,
            None => return,
        }
    };
    if info.nomodule || !is_js_script_type(&info.script_type) {
        return;
    }
    if let Some(ref src) = info.src {
        process_external_script(engine, host, node, src, &info);
    } else {
        process_inline_script(engine, host, node, &info);
    }
}

fn link_stylesheet_target(page: &WavePage, base: &Url, node: NodeId) -> Option<String> {
    let (_, rel) = page.get_attribute(node, &LocalName::from("rel"))?;
    if !rel
        .split_ascii_whitespace()
        .any(|token| token.eq_ignore_ascii_case("stylesheet"))
    {
        return None;
    }
    let (_, href) = page.get_attribute(node, &LocalName::from("href"))?;
    Some(
        base.join(href)
            .ok()
            .or_else(|| Url::parse(href).ok())
            .map(|url| url.to_string())
            .unwrap_or_else(|| href.to_owned()),
    )
}

fn queue_unloaded_styles(engine: &mut crate::WaveWindEngine) {
    let hrefs = {
        let mut s = engine.state.borrow_mut();
        std::mem::take(&mut s.pending_style_hrefs)
    };
    if hrefs.is_empty() {
        return;
    }
    let candidates = {
        let s = engine.state.borrow();
        let root = s.page.document_root();
        let mut out = Vec::new();
        for node in s.page.get_elements_by_tag_name(root, "link") {
            if s.handled_style_nodes.contains(&node.raw()) {
                continue;
            }
            let Some(resolved) = link_stylesheet_target(&s.page, &s.url, node) else {
                continue;
            };
            if hrefs.contains(&resolved) {
                out.push((node.raw(), resolved));
            }
        }
        out
    };
    if candidates.is_empty() {
        return;
    }
    let mut s = engine.state.borrow_mut();
    for (node_raw, url) in candidates {
        if !s.handled_style_nodes.insert(node_raw) {
            continue;
        }
        let id = s.next_resource_load_id + 1;
        s.next_resource_load_id = id;
        s.pending_style_loads.push(PendingResourceLoad {
            id,
            node_raw,
            url,
            is_module: false,
        });
    }
}

fn drain_pending_links(engine: &mut crate::WaveWindEngine, host: &mut WaveWindHost) -> bool {
    let links: Vec<NodeId> = {
        let mut s = engine.state.borrow_mut();
        std::mem::take(&mut s.pending_links)
    };
    let had_links = !links.is_empty();
    for node in links {
        engine
            .state
            .borrow_mut()
            .handled_style_nodes
            .insert(node.raw());
        dispatch_node_event(engine, host, node, "load");
        drain_script_jobs(engine, host);
    }
    had_links
}

pub(super) fn flush_pending_resources(engine: &mut crate::WaveWindEngine, host: &mut WaveWindHost) {
    for _ in 0..MAX_RESOURCE_FLUSH_ROUNDS {
        let had_links = drain_pending_links(engine, host);
        queue_unloaded_styles(engine);
        let scripts: Vec<NodeId> = {
            let mut s = engine.state.borrow_mut();
            std::mem::take(&mut s.pending_scripts)
        };
        if scripts.is_empty() {
            if !had_links {
                break;
            }
            continue;
        }
        for node in scripts {
            process_pending_script(engine, host, node);
        }
    }
}

const SAVED_GLOBALS: [&str; 7] = [
    "Document",
    "Node",
    "MutationObserver",
    "IntersectionObserver",
    "ResizeObserver",
    "PerformanceObserver",
    "ReportingObserver",
];

fn window_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(ErrorKind::TypeError, "Illegal constructor"))
}

fn ensure_node_global(vm: &mut Vm, host: &mut WaveWindHost) {
    vm.with_rooted(std::iter::empty::<Value>(), |vm| {
        ensure_node_global_rooted(vm, host)
    });
}

fn ensure_node_global_rooted(vm: &mut Vm, host: &mut WaveWindHost) {
    let Some(global) = vm.global_object else {
        return;
    };
    host.state.borrow_mut().strings.clear_interned_cache();
    let store = ensure_store(vm);
    vm.root_temp(store);
    ensure_window_global(vm, host, global, store);
    ensure_dom_compat_globals(vm, host, store);
    for name in SAVED_GLOBALS {
        ensure_saved_global(vm, host, global, store, name);
    }
}

fn proto_of_global(vm: &mut Vm, host: &mut WaveWindHost, name: &str) -> Option<ObjectId> {
    let global = Value::from_object(vm.global_object?);
    let ctor_atom = vm.intern(name);
    let ctor = get_property(vm, host, global, ctor_atom).ok()?;
    if !ctor.is_object() {
        return None;
    }
    vm.root_temp(ctor);
    let proto_atom = vm.intern("prototype");
    get_property(vm, host, ctor, proto_atom).ok()?.as_object()
}

fn has_own_property(vm: &mut Vm, host: &mut WaveWindHost, obj: ObjectId, name: &str) -> bool {
    let key = intern_js_str(vm, name);
    get_own_property_desc(vm, host, Value::from_object(obj), key)
        .ok()
        .flatten()
        .is_some()
}

fn ensure_dom_compat_globals(vm: &mut Vm, host: &mut WaveWindHost, store: Value) {
    let marker = vm.intern("__ks_dom_compat");
    let installed = get_property(vm, host, store, marker)
        .ok()
        .is_some_and(|value| value.as_bool().unwrap_or(false));
    if installed {
        return;
    }
    if let Some(proto) = proto_of_global(vm, host, "HTMLOutputElement")
        && !has_own_property(vm, host, proto, "labels")
    {
        install_accessor(vm, host, proto, "labels", Some(output_labels_get), None);
    }
    if let Some(proto) = proto_of_global(vm, host, "Element") {
        install_method(
            vm,
            host,
            proto,
            "checkVisibility",
            element_check_visibility_fixed,
        );
    }
    let _ = set_property(vm, host, store, marker, Value::TRUE, false);
}

fn output_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let labels = with_state(|state| {
        let page = &state.page;
        let root = page.document_root();
        let id = page
            .get_attribute(node, &LocalName::from("id"))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default();
        let mut labels = Vec::new();
        for label in page.get_elements_by_tag_name(root, "label") {
            let is_for = !id.is_empty()
                && page
                    .get_attribute(label, &LocalName::from("for"))
                    .is_some_and(|(_, value)| value == id.as_str());
            if is_for || page.contains(label, node) {
                labels.push(label);
            }
        }
        labels
    });
    let items: Vec<Value> = labels
        .into_iter()
        .map(|label| with_state_mut(|state| state.wrap_node(vm, label)))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn element_check_visibility_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::FALSE);
    };
    let options = args.first().copied().unwrap_or(Value::UNDEFINED);
    let check_opacity = option_bool(vm, host, options, "opacityProperty")
        .or_else(|| option_bool(vm, host, options, "checkOpacity"))
        .unwrap_or(false);
    let check_visibility = option_bool(vm, host, options, "visibilityProperty")
        .or_else(|| option_bool(vm, host, options, "checkVisibilityCSS"))
        .unwrap_or(false);
    let visible = with_state_mut(|state| {
        state.page.ensure_layout();
        node_visible_for_check(&state.page, node, check_opacity, check_visibility)
    });
    Ok(if visible { Value::TRUE } else { Value::FALSE })
}

fn option_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> Option<bool> {
    if !options.is_object() {
        return None;
    }
    let atom = vm.intern(name);
    get_property(vm, host, options, atom)
        .ok()
        .and_then(|value| value.as_bool())
}

fn parent_or_shadow_host(page: &WavePage, id: NodeId) -> Option<NodeId> {
    if let Some(parent) = page.parent_node(id) {
        return Some(parent);
    }
    page.doc.shadow_root_data(id).map(|data| data.host)
}

fn node_is_connected_flat(page: &WavePage, node: NodeId) -> bool {
    let root = page.document_root();
    let mut cur = Some(node);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        cur = parent_or_shadow_host(page, id);
    }
    false
}

fn node_visible_for_check(
    page: &WavePage,
    node: NodeId,
    check_opacity: bool,
    check_visibility: bool,
) -> bool {
    if page.has_attribute(node, &LocalName::from("hidden")) {
        return false;
    }
    if !node_is_connected_flat(page, node) {
        return false;
    }
    let mut opacity = 1.0_f32;
    let mut current = Some(node);
    while let Some(id) = current {
        if !page.doc.is_element(id) {
            current = parent_or_shadow_host(page, id);
            continue;
        }
        if id != node && closed_details_hides(page, id, node) {
            return false;
        }
        let Some((hidden, value)) = computed_hidden_for_check(page, id, node, check_visibility)
        else {
            return false;
        };
        if hidden {
            return false;
        }
        if check_opacity {
            opacity *= value;
            if opacity <= 0.0 {
                return false;
            }
        }
        current = parent_or_shadow_host(page, id);
    }
    true
}

fn computed_hidden_for_check(
    page: &WavePage,
    id: NodeId,
    node: NodeId,
    check_visibility: bool,
) -> Option<(bool, f32)> {
    page.doc.with_computed_style(id, |cv| {
        use style::values::computed::{ContentVisibility, Visibility};
        let display = *cv.get_box().get_display();
        let hidden = display.is_none()
            || *cv.get_box().get_content_visibility() == ContentVisibility::Hidden
            || (id == node && display.is_contents())
            || (id == node
                && check_visibility
                && cv.get_inherited_box().visibility != Visibility::Visible);
        (hidden, cv.get_effects().opacity)
    })
}

fn closed_details_hides(page: &WavePage, ancestor: NodeId, node: NodeId) -> bool {
    let is_details = page.local_name(ancestor).is_some_and(|name| {
        let text: &str = name.as_ref();
        text.eq_ignore_ascii_case("details")
    });
    if !is_details {
        return false;
    }
    if page.has_attribute(ancestor, &LocalName::from("open")) {
        return false;
    }
    let summary = page.child_nodes(ancestor).into_iter().find(|&child| {
        page.local_name(child).is_some_and(|name| {
            let text: &str = name.as_ref();
            text.eq_ignore_ascii_case("summary")
        })
    });
    !summary.is_some_and(|summary| page.contains(summary, node))
}

fn ensure_window_global(vm: &mut Vm, host: &mut WaveWindHost, global: ObjectId, store: Value) {
    let atom = vm.intern("Window");
    let global_val = Value::from_object(global);
    let current = get_property(vm, host, global_val, atom).unwrap_or(Value::UNDEFINED);
    vm.root_temp(current);
    let saved_atom = vm.intern("__ks_saved_Window");
    let saved = get_property(vm, host, store, saved_atom).unwrap_or(Value::UNDEFINED);
    vm.root_temp(saved);
    if current.is_undefined() && saved.is_undefined() {
        let ctor = install_window_ctor(vm, host, global);
        vm.root_temp(ctor);
        let _ = set_property(vm, host, store, saved_atom, ctor, false);
        return;
    }
    if current.is_undefined() {
        let _ = set_property(vm, host, global_val, atom, saved, false);
        return;
    }
    if saved.is_undefined() {
        let _ = set_property(vm, host, store, saved_atom, current, false);
    }
}

fn install_window_ctor(vm: &mut Vm, host: &mut WaveWindHost, global: ObjectId) -> Value {
    let parent = vm.heap.header(global).proto;
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = parent.or(vm.intrinsics.object_proto);
    let proto_id = vm.heap.alloc_object(SlabClass::Class0, header);
    vm.root_temp(Value::from_object(proto_id));
    let ctor_id = crate::state::install_ctor(vm, host, "Window", proto_id, window_ctor);
    let mut global_header = vm.heap.header(global);
    global_header.proto = Some(proto_id);
    vm.heap.set_header(global, &global_header);
    vm.heap.shapes.bump_proto_for_object(global);
    Value::from_object(ctor_id)
}

fn ensure_saved_global(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    global: ObjectId,
    store: Value,
    name: &str,
) {
    let atom = vm.intern(name);
    let global_val = Value::from_object(global);
    let current = get_property(vm, host, global_val, atom).unwrap_or(Value::UNDEFINED);
    vm.root_temp(current);
    let saved_atom = vm.intern(&format!("__ks_saved_{name}"));
    let saved = get_property(vm, host, store, saved_atom).unwrap_or(Value::UNDEFINED);
    vm.root_temp(saved);
    if current.is_undefined() && !saved.is_undefined() {
        let _ = set_property(vm, host, global_val, atom, saved, false);
        return;
    }
    if !current.is_undefined() && saved.is_undefined() {
        let _ = set_property(vm, host, store, saved_atom, current, false);
    }
}

/// Per-call Wind fuel budget: about 2 s of a tight loop, past a 1 s Playwright timeout yet
/// finite so a runaway loop unwinds before teardown.
const EVAL_FUEL: u64 = 1_200_000_000;

pub(super) fn cdp_runtime_evaluate(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let expression = require_str(params, "expression")?;
    let return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let await_promise = opt_bool(params, "awaitPromise").unwrap_or(false);
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    ensure_node_global(vm, &mut host);
    vm.reset_fuel(EVAL_FUEL);
    let value = match vm.eval_source(expression, &mut host) {
        Ok(value) => value,
        Err(err) => {
            vm.reset_fuel(u64::MAX);
            let response = exception_from_error(vm, &err);
            flush_pending_resources(engine, &mut host);
            return Ok(response);
        }
    };
    let outcome = vm.with_rooted([value], |vm| -> CdpResult {
        let has_anim = crate::state::with_state_mut(|s| {
            if !s.timers.entries.is_empty() && s.page.layout_dirty {
                s.page.ensure_layout();
            }
            s.page.doc.has_active_animations()
        });
        let (advance, budget) = if has_anim {
            (false, 0.0)
        } else {
            (true, 1000.0)
        };
        let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 2048, advance, budget);
        match settle_await(vm, &mut host, value, await_promise) {
            Ok(result) => {
                let remote = format_remote_object(vm, &mut host, result, return_by_value);
                Ok(runtime_ok(remote))
            }
            Err(failure) => Ok(await_exception(vm, &mut host, failure)),
        }
    });
    vm.reset_fuel(u64::MAX);
    flush_pending_resources(engine, &mut host);
    outcome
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
    ensure_node_global(vm, &mut host);
    vm.reset_fuel(EVAL_FUEL);
    let wrapped = format!("({function_declaration})");
    let func = match vm.eval_source(&wrapped, &mut host) {
        Ok(value) => value,
        Err(err) => {
            vm.reset_fuel(u64::MAX);
            return Ok(exception_from_error(vm, &err));
        }
    };
    if !is_callable(&*vm, func) {
        vm.reset_fuel(u64::MAX);
        return Ok(exception_result(
            "Function declaration did not evaluate to a function",
        ));
    }
    let outcome = vm.with_rooted([func], |vm| -> CdpResult {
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
            Err(err) => return Ok(exception_from_error(vm, &err)),
        };
        vm.root_temp(result);
        let has_anim = crate::state::with_state_mut(|s| {
            if !s.timers.entries.is_empty() && s.page.layout_dirty {
                s.page.ensure_layout();
            }
            s.page.doc.has_active_animations()
        });
        let (advance, budget) = if has_anim {
            (false, 0.0)
        } else {
            (true, 1000.0)
        };
        let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 2048, advance, budget);
        match settle_await(vm, &mut host, result, await_promise) {
            Ok(value) => {
                let remote = format_remote_object(vm, &mut host, value, return_by_value);
                Ok(runtime_ok(remote))
            }
            Err(failure) => Ok(await_exception(vm, &mut host, failure)),
        }
    });
    vm.reset_fuel(u64::MAX);
    flush_pending_resources(engine, &mut host);
    outcome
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

fn property_entry(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    name: &str,
    desc: Option<PropDesc>,
) -> Json {
    let (enumerable, configurable) = match desc {
        Some(desc) => (
            desc.enumerable.unwrap_or(true),
            desc.configurable.unwrap_or(true),
        ),
        None => (true, true),
    };
    let mut fields = vec![("name", Json::String(name.to_owned()))];
    match desc {
        Some(desc) if desc.is_accessor() => {
            let get = desc.get.unwrap_or(Value::UNDEFINED);
            let set = desc.set.unwrap_or(Value::UNDEFINED);
            vm.root_temp(get);
            vm.root_temp(set);
            let get_remote = format_remote_object(vm, &mut *host, get, false);
            let set_remote = format_remote_object(vm, &mut *host, set, false);
            fields.push(("get", get_remote));
            fields.push(("set", set_remote));
        }
        Some(desc) => {
            let prop_value = desc.value.unwrap_or(Value::UNDEFINED);
            vm.root_temp(prop_value);
            let remote = format_remote_object(vm, &mut *host, prop_value, false);
            fields.push(("value", remote));
            fields.push(("writable", Json::Bool(desc.writable.unwrap_or(true))));
        }
        None => {
            let remote = format_remote_object(vm, &mut *host, Value::UNDEFINED, false);
            fields.push(("value", remote));
            fields.push(("writable", Json::Bool(true)));
        }
    }
    fields.push(("enumerable", Json::Bool(enumerable)));
    fields.push(("configurable", Json::Bool(configurable)));
    fields.push(("isOwn", Json::Bool(true)));
    json_obj(fields)
}

pub(super) fn cdp_runtime_get_properties(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let object_id = require_str(params, "objectId")?;
    let own_properties = opt_bool(params, "ownProperties").unwrap_or(false);
    let accessor_only = opt_bool(params, "accessorPropertiesOnly").unwrap_or(false);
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
        let keys = if own_properties {
            own_property_keys(vm, &mut host, value)
        } else {
            own_enumerable_keys(vm, &mut host, value)
        }
        .map_err(|err| CdpError::new(-32000, format!("{err}")))?;
        let names = keys
            .iter()
            .filter(|key| key.is_string())
            .map(|&key| with_js_str(vm, key, |text| text.to_owned()))
            .collect::<Vec<_>>();
        let mut properties = Vec::with_capacity(names.len());
        for name in names {
            let key_value = intern_js_str(vm, &name);
            vm.root_temp(key_value);
            let desc = get_own_property_desc(vm, &mut host, value, key_value)
                .ok()
                .flatten();
            if accessor_only && !desc.as_ref().is_some_and(PropDesc::is_accessor) {
                continue;
            }
            properties.push(property_entry(vm, &mut host, &name, desc));
        }
        Ok(json_obj(vec![
            ("result", Json::Array(properties)),
            ("internalProperties", Json::Array(Vec::new())),
        ]))
    })
}
