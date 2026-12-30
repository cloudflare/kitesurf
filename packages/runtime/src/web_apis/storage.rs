// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `localStorage`, `sessionStorage` and `StorageEvent` Web Storage bindings.

use wind::atom::Atom;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, delete_element, get_own_property_desc, own_property_keys,
    set_property,
};

use crate::state::{
    StorageEventOp, StorageEventRecord, install_accessor, install_ctor, install_data,
    make_js_array, make_proto, type_error, with_state, with_state_mut,
};

use super::dom_exception::throw_dom_exception;
use super::event_core::apply_init_event;
use super::event_dispatch::dispatch_window_event_value;
use super::event_init::create_event_obj;
use super::helpers::{
    arg, arg_string, bool_val, define_hidden, get_hidden, global_object_id, global_value,
    illegal_constructor, install_symbol_data, new_object_with_proto, proto_of_global, registry_get,
    registry_set, set_prop_named, str_value, this_obj, to_bool, value_to_number, value_to_string,
};
use super::timers::timer_schedule;

const STORAGE_QUOTA_BYTES: usize = 5 * 1024 * 1024;
const STORAGE_SESSION_KEY: &str = "__ks_storage_session";

fn storage_same_origin() -> bool {
    with_state(|s| s.sandbox.same_origin)
}

fn sandbox_storage_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, message: &str) -> JsError {
    throw_dom_exception(vm, host, "SecurityError", message)
}

fn window_local_storage_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !storage_same_origin() {
        let message = "Failed to read the 'localStorage' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(sandbox_storage_error(vm, host, message));
    }
    Ok(with_state(|s| s.local_storage_obj)
        .map(Value::from_object)
        .unwrap_or(Value::NULL))
}

fn window_session_storage_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !storage_same_origin() {
        let message = "Failed to read the 'sessionStorage' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(sandbox_storage_error(vm, host, message));
    }
    Ok(with_state(|s| s.session_storage_obj)
        .map(Value::from_object)
        .unwrap_or(Value::NULL))
}

// ---------------------------------------------------------------------------
// Stored string encoding and map helpers
// ---------------------------------------------------------------------------

fn encode_units(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len());
    for &unit in units {
        let scalar = match unit {
            0xD800..=0xDFFF => 0x10000 + u32::from(unit - 0xD800),
            _ => u32::from(unit),
        };
        if let Some(ch) = char::from_u32(scalar) {
            out.push(ch);
        }
    }
    out
}

fn decode_storage_string(vm: &mut Vm, stored: &str) -> Value {
    let mut units = Vec::with_capacity(stored.len());
    for ch in stored.chars() {
        let scalar = ch as u32;
        let unit = if (0x10000..=0x107FF).contains(&scalar) {
            (0xD800 + (scalar - 0x10000)) as u16
        } else {
            scalar as u16
        };
        units.push(unit);
    }
    Value::from_string(vm.heap.alloc_utf16(&units))
}

fn storage_string_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if let Some(sid) = value.as_string() {
        let units = vm.heap.string_code_units(sid);
        return Ok(encode_units(&units));
    }
    let text = value_to_string(vm, host, value)?;
    let units: Vec<u16> = text.encode_utf16().collect();
    Ok(encode_units(&units))
}

fn property_key_string(vm: &Vm, key: Value) -> Option<String> {
    let sid = key.as_string()?;
    let units = vm.heap.string_code_units(sid);
    Some(encode_units(&units))
}

fn storage_map_get(is_session: bool, key: &str) -> Option<String> {
    with_state(|s| {
        let map = if is_session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.get(key).cloned()
    })
}

fn storage_map_keys(is_session: bool) -> Vec<String> {
    with_state(|s| {
        let map = if is_session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort();
        keys
    })
}

fn storage_map_len(is_session: bool) -> u32 {
    with_state(|s| {
        let map = if is_session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.len() as u32
    })
}

fn storage_map_insert(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    is_session: bool,
    key: String,
    value: String,
) -> Result<(), JsError> {
    let old = storage_map_get(is_session, &key);
    let old_size = old.as_ref().map_or(0, String::len);
    let total = with_state(|s| {
        let map = if is_session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
    });
    let new_total = if old.is_some() {
        total.saturating_sub(old_size).saturating_add(value.len())
    } else {
        total.saturating_add(key.len()).saturating_add(value.len())
    };
    if new_total > STORAGE_QUOTA_BYTES {
        return Err(throw_dom_exception(
            vm,
            host,
            "QuotaExceededError",
            "The quota has been exceeded.",
        ));
    }
    let previous = with_state_mut(|s| {
        let map = if is_session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.insert(key.clone(), value.clone())
    });
    if previous.as_deref() == Some(value.as_str()) {
        return Ok(());
    }
    with_state_mut(|s| {
        s.storage_events.push(StorageEventRecord {
            is_session,
            op: StorageEventOp::Set {
                key: key.clone(),
                value: value.clone(),
            },
        });
    });
    queue_storage_event(
        vm,
        host,
        is_session,
        Some(&key),
        previous.as_deref(),
        Some(&value),
    );
    Ok(())
}

fn storage_map_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, is_session: bool, key: &str) {
    let old = with_state_mut(|s| {
        let map = if is_session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.remove(key)
    });
    if let Some(old) = old {
        with_state_mut(|s| {
            s.storage_events.push(StorageEventRecord {
                is_session,
                op: StorageEventOp::Remove {
                    key: key.to_owned(),
                },
            });
        });
        queue_storage_event(vm, host, is_session, Some(key), Some(&old), None);
    }
}

fn storage_map_clear(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, is_session: bool) {
    let had_items = with_state(|s| {
        let map = if is_session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        !map.is_empty()
    });
    if !had_items {
        return;
    }
    with_state_mut(|s| {
        let map = if is_session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.clear();
        s.storage_events.push(StorageEventRecord {
            is_session,
            op: StorageEventOp::Clear,
        });
    });
    queue_storage_event(vm, host, is_session, None, None, None);
}

// ---------------------------------------------------------------------------
// StorageEvent delivery
// ---------------------------------------------------------------------------

fn queue_storage_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    is_session: bool,
    key: Option<&str>,
    old_value: Option<&str>,
    new_value: Option<&str>,
) {
    let area = with_state(|s| {
        if is_session {
            s.session_storage_obj
        } else {
            s.local_storage_obj
        }
    });
    let event = create_event_obj(vm, host, "StorageEvent", "storage", false, false);
    if !event.is_object() {
        return;
    }
    let key_val = match key {
        Some(k) => decode_storage_string(vm, k),
        None => Value::NULL,
    };
    let old_val = match old_value {
        Some(v) => decode_storage_string(vm, v),
        None => Value::NULL,
    };
    let new_val = match new_value {
        Some(v) => decode_storage_string(vm, v),
        None => Value::NULL,
    };
    let url = with_state(|s| s.url.to_string());
    let _ = set_prop_named(vm, host, event, "key", key_val);
    let _ = set_prop_named(vm, host, event, "oldValue", old_val);
    let _ = set_prop_named(vm, host, event, "newValue", new_val);
    let url_val = str_value(vm, &url);
    let _ = set_prop_named(vm, host, event, "url", url_val);
    let area_val = area.map(Value::from_object).unwrap_or(Value::NULL);
    let _ = set_prop_named(vm, host, event, "storageArea", area_val);
    if let Ok(callback) = registry_get(vm, host, "storageEventDeliver") {
        let _ = timer_schedule(vm, 0.0, None, callback, vec![event], false);
    }
}

fn storage_event_deliver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    if event.is_object() {
        let _ = dispatch_window_event_value(vm, host, event);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Storage prototype methods
// ---------------------------------------------------------------------------

pub(super) fn storage_is_session(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, bool), JsError> {
    if !storage_same_origin() {
        let message = "Failed to access 'Storage': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(sandbox_storage_error(vm, host, message));
    }
    let obj = this_obj(this)?;
    let (is_local, is_session) = with_state(|s| {
        (
            s.local_storage_obj == Some(obj),
            s.session_storage_obj == Some(obj),
        )
    });
    if is_session {
        Ok((obj, true))
    } else if is_local {
        Ok((obj, false))
    } else {
        Err(type_error("Illegal invocation"))
    }
}

pub(super) fn storage_get_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'getItem' on 'Storage': 1 argument required, but only 0 present.",
        ));
    }
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = storage_string_from_value(vm, host, arg(args, 0))?;
    Ok(match storage_map_get(session, &key) {
        Some(value) => decode_storage_string(vm, &value),
        None => Value::NULL,
    })
}

pub(super) fn storage_set_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error(
            "Failed to execute 'setItem' on 'Storage': 2 arguments required, but only 1 present.",
        ));
    }
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = storage_string_from_value(vm, host, arg(args, 0))?;
    let value = storage_string_from_value(vm, host, arg(args, 1))?;
    storage_map_insert(vm, host, session, key, value)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn storage_remove_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'removeItem' on 'Storage': 1 argument required, but only 0 present.",
        ));
    }
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = storage_string_from_value(vm, host, arg(args, 0))?;
    storage_map_remove(vm, host, session, &key);
    Ok(Value::UNDEFINED)
}

pub(super) fn storage_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    storage_map_clear(vm, host, session);
    Ok(Value::UNDEFINED)
}

fn to_uint32(number: f64) -> u32 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as u32
}

pub(super) fn storage_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'key' on 'Storage': 1 argument required, but only 0 present.",
        ));
    }
    let (_, session) = storage_is_session(vm, host, this)?;
    let raw = value_to_number(vm, host, arg(args, 0))?;
    let index = to_uint32(raw) as usize;
    let keys = storage_map_keys(session);
    Ok(match keys.get(index) {
        Some(key) => decode_storage_string(vm, key),
        None => Value::NULL,
    })
}

pub(super) fn storage_length_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    Ok(Value::from_u32(storage_map_len(session)))
}

// ---------------------------------------------------------------------------
// Storage proxy traps
// ---------------------------------------------------------------------------

fn handler_is_session(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
) -> Result<bool, JsError> {
    if !storage_same_origin() {
        let message = "Failed to access 'Storage': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(sandbox_storage_error(vm, host, message));
    }
    let Some(obj) = handler.as_object() else {
        return Ok(false);
    };
    Ok(get_hidden(vm, host, obj, STORAGE_SESSION_KEY)
        .map(|v| v == Value::TRUE)
        .unwrap_or(false))
}

fn proto_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_obj: ObjectId,
    key: Value,
) -> Result<bool, JsError> {
    let mut current = vm.heap.proto_of(target_obj);
    while let Some(id) = current {
        if get_own_property_desc(vm, host, Value::from_object(id), key)?.is_some() {
            return Ok(true);
        }
        current = vm.heap.proto_of(id);
    }
    Ok(false)
}

fn proto_lookup(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_obj: ObjectId,
    recv: Value,
    key: Value,
) -> Result<Option<Value>, JsError> {
    let mut current = vm.heap.proto_of(target_obj);
    while let Some(id) = current {
        if let Some(desc) = get_own_property_desc(vm, host, Value::from_object(id), key)? {
            if let Some(value) = desc.value {
                return Ok(Some(value));
            }
            if let Some(getter) = desc.get
                && wind::vm::is_callable(vm, getter)
            {
                return Ok(Some(vm.call_value(getter, recv, &[], host)?));
            }
            return Ok(Some(Value::UNDEFINED));
        }
        current = vm.heap.proto_of(id);
    }
    Ok(None)
}

fn target_symbol_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    target_obj: ObjectId,
    receiver: Value,
    key: Value,
) -> Result<Value, JsError> {
    if let Some(desc) = get_own_property_desc(vm, host, target, key)? {
        if let Some(value) = desc.value {
            return Ok(value);
        }
        if let Some(getter) = desc.get
            && wind::vm::is_callable(vm, getter)
        {
            return vm.call_value(getter, receiver, &[], host);
        }
        return Ok(Value::UNDEFINED);
    }
    Ok(proto_lookup(vm, host, target_obj, receiver, key)?.unwrap_or(Value::UNDEFINED))
}

fn storage_trap_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let receiver = arg(args, 2);
    let Some(target_obj) = target.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if key.is_symbol() {
        return target_symbol_get(vm, host, target, target_obj, receiver, key);
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::UNDEFINED);
    };
    if let Some(value) = proto_lookup(vm, host, target_obj, receiver, key)? {
        return Ok(value);
    }
    let session = handler_is_session(vm, host, this)?;
    Ok(match storage_map_get(session, &text) {
        Some(value) => decode_storage_string(vm, &value),
        None => Value::UNDEFINED,
    })
}

fn storage_trap_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let value = arg(args, 2);
    if let Some(sym) = key.as_symbol() {
        let ok = set_property(vm, host, target, Atom::from_symbol(sym), value, false)?;
        return Ok(bool_val(ok));
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    let session = handler_is_session(vm, host, this)?;
    let converted = storage_string_from_value(vm, host, value)?;
    storage_map_insert(vm, host, session, text, converted)?;
    Ok(Value::TRUE)
}

fn storage_trap_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let Some(target_obj) = target.as_object() else {
        return Ok(Value::FALSE);
    };
    if key.is_symbol() {
        let present = get_own_property_desc(vm, host, target, key)?.is_some()
            || proto_has(vm, host, target_obj, key)?;
        return Ok(bool_val(present));
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    let session = handler_is_session(vm, host, this)?;
    if storage_map_get(session, &text).is_some() {
        return Ok(Value::TRUE);
    }
    Ok(bool_val(proto_has(vm, host, target_obj, key)?))
}

fn storage_trap_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let ok = delete_element(vm, host, target, key)?;
        return Ok(bool_val(ok));
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::TRUE);
    };
    let session = handler_is_session(vm, host, this)?;
    storage_map_remove(vm, host, session, &text);
    Ok(Value::TRUE)
}

fn storage_trap_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let Some(target_obj) = target.as_object() else {
        return Ok(make_js_array(vm, host, &[], None));
    };
    let session = handler_is_session(vm, host, this)?;
    let mut keys: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for stored in storage_map_keys(session) {
        let key_val = decode_storage_string(vm, &stored);
        if proto_has(vm, host, target_obj, key_val)? {
            continue;
        }
        seen.push(stored);
        keys.push(key_val);
    }
    for key in own_property_keys(vm, host, target)? {
        if key.is_symbol() {
            keys.push(key);
            continue;
        }
        let Some(text) = property_key_string(vm, key) else {
            continue;
        };
        if seen.contains(&text) {
            continue;
        }
        seen.push(text);
        keys.push(key);
    }
    Ok(make_js_array(vm, host, &keys, None))
}

fn own_field_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    let key = str_value(vm, name);
    get_own_property_desc(vm, host, obj, key)
        .ok()
        .flatten()
        .and_then(|desc| desc.value)
}

fn js_to_prop_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value) -> PropDesc {
    PropDesc {
        value: own_field_value(vm, host, obj, "value"),
        get: own_field_value(vm, host, obj, "get"),
        set: own_field_value(vm, host, obj, "set"),
        writable: own_field_value(vm, host, obj, "writable").map(|v| to_bool(vm, v)),
        enumerable: own_field_value(vm, host, obj, "enumerable").map(|v| to_bool(vm, v)),
        configurable: own_field_value(vm, host, obj, "configurable").map(|v| to_bool(vm, v)),
    }
}

fn prop_desc_to_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, desc: PropDesc) -> Value {
    let mut entries: Vec<(&str, Value)> = Vec::new();
    if let Some(value) = desc.value {
        entries.push(("value", value));
    }
    if let Some(get) = desc.get {
        entries.push(("get", get));
    }
    if let Some(set) = desc.set {
        entries.push(("set", set));
    }
    if let Some(writable) = desc.writable {
        entries.push(("writable", bool_val(writable)));
    }
    if let Some(enumerable) = desc.enumerable {
        entries.push(("enumerable", bool_val(enumerable)));
    }
    if let Some(configurable) = desc.configurable {
        entries.push(("configurable", bool_val(configurable)));
    }
    let obj = new_object_with_proto(vm, None);
    for (name, value) in entries {
        install_data(vm, host, obj, name, value, true, true, true);
    }
    Value::from_object(obj)
}

fn storage_trap_get_own_desc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let Some(target_obj) = target.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if key.is_symbol() {
        let desc = get_own_property_desc(vm, host, target, key)?;
        return Ok(match desc {
            Some(desc) => prop_desc_to_js(vm, host, desc),
            None => Value::UNDEFINED,
        });
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::UNDEFINED);
    };
    if proto_has(vm, host, target_obj, key)? {
        return Ok(Value::UNDEFINED);
    }
    let session = handler_is_session(vm, host, this)?;
    let Some(stored) = storage_map_get(session, &text) else {
        return Ok(Value::UNDEFINED);
    };
    let desc = PropDesc::data(decode_storage_string(vm, &stored), true, true, true);
    Ok(prop_desc_to_js(vm, host, desc))
}

fn storage_trap_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let desc_obj = arg(args, 2);
    let desc = js_to_prop_desc(vm, host, desc_obj);
    if key.is_symbol() {
        let ok = define_own_property(vm, host, target, key, &desc)?;
        return Ok(bool_val(ok));
    }
    let Some(text) = property_key_string(vm, key) else {
        return Ok(Value::FALSE);
    };
    let session = handler_is_session(vm, host, this)?;
    if let Some(value) = desc.value {
        let converted = storage_string_from_value(vm, host, value)?;
        storage_map_insert(vm, host, session, text, converted)?;
    }
    Ok(Value::TRUE)
}

fn create_storage_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    is_session: bool,
) -> Result<ObjectId, JsError> {
    let target = new_object_with_proto(vm, Some(proto));
    let handler = new_object_with_proto(vm, None);
    define_hidden(vm, host, handler, STORAGE_SESSION_KEY, bool_val(is_session));
    let traps: [(&str, NativeFnPtr); 7] = [
        ("get", storage_trap_get),
        ("set", storage_trap_set),
        ("has", storage_trap_has),
        ("deleteProperty", storage_trap_delete),
        ("ownKeys", storage_trap_own_keys),
        ("getOwnPropertyDescriptor", storage_trap_get_own_desc),
        ("defineProperty", storage_trap_define),
    ];
    for (name, func) in traps {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, func);
        install_data(vm, host, handler, name, function, true, false, true);
    }
    let proxy_ctor = global_value(vm, "Proxy");
    if !proxy_ctor.is_object() {
        return Err(type_error("Proxy is not available"));
    }
    let target_val = Value::from_object(target);
    let handler_val = Value::from_object(handler);
    let proxy =
        vm.construct_value_with_target(host, proxy_ctor, &[target_val, handler_val], proxy_ctor)?;
    proxy
        .as_object()
        .ok_or_else(|| type_error("Storage proxy is not an object"))
}

// ---------------------------------------------------------------------------
// StorageEvent constructor and initStorageEvent
// ---------------------------------------------------------------------------

fn storage_event_ctor_wrapper(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ctor = registry_get(vm, host, "storageEventCtor")?;
    if this.to_bits() != ctor.to_bits() {
        return Err(type_error(
            "Failed to construct 'StorageEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        ));
    }
    if args.is_empty() {
        return Err(type_error(
            "Failed to construct 'StorageEvent': 1 argument required, but only 0 present.",
        ));
    }
    let original = registry_get(vm, host, "origStorageEventCtor")?;
    vm.call_value(original, this, args, host)
}

fn optional_nullable_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<String>, JsError> {
    if value.is_nullish() {
        return Ok(None);
    }
    Ok(Some(value_to_string(vm, host, value)?))
}

fn storage_event_init_storage_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'initStorageEvent' on 'StorageEvent': 1 argument required, but only 0 present.",
        ));
    }
    let obj = this_obj(this)?;
    let event_type = arg_string(vm, host, args, 0)?;
    let bubbles = to_bool(vm, arg(args, 1));
    let cancelable = to_bool(vm, arg(args, 2));
    let key = optional_nullable_string(vm, host, arg(args, 3))?;
    let old_value = optional_nullable_string(vm, host, arg(args, 4))?;
    let new_value = optional_nullable_string(vm, host, arg(args, 5))?;
    let url = if arg(args, 6).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 6)?
    };
    let area = if arg(args, 7).is_nullish() {
        Value::NULL
    } else {
        arg(args, 7)
    };
    apply_init_event(vm, host, this, obj, &event_type, bubbles, cancelable)?;
    let key_val = match key {
        Some(k) => str_value(vm, &k),
        None => Value::NULL,
    };
    let old_val = match old_value {
        Some(v) => str_value(vm, &v),
        None => Value::NULL,
    };
    let new_val = match new_value {
        Some(v) => str_value(vm, &v),
        None => Value::NULL,
    };
    let _ = set_prop_named(vm, host, this, "key", key_val);
    let _ = set_prop_named(vm, host, this, "oldValue", old_val);
    let _ = set_prop_named(vm, host, this, "newValue", new_val);
    let url_val = str_value(vm, &url);
    let _ = set_prop_named(vm, host, this, "url", url_val);
    let _ = set_prop_named(vm, host, this, "storageArea", area);
    Ok(Value::UNDEFINED)
}

fn install_storage_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: i32,
) {
    let atom = vm.intern(name);
    let function = vm.register_native(atom, func);
    if let Some(id) = function.as_object() {
        install_data(
            vm,
            host,
            id,
            "length",
            Value::from_i32(length),
            false,
            false,
            true,
        );
        let name_val = str_value(vm, name);
        install_data(vm, host, id, "name", name_val, false, false, true);
    }
    install_data(vm, host, target, name, function, true, false, true);
}

fn install_storage_event_override(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let original = global_value(vm, "StorageEvent");
    if !original.is_object() {
        return;
    }
    let Ok(Some(proto)) = proto_of_global(vm, host, "StorageEvent") else {
        return;
    };
    let _ = registry_set(vm, host, "origStorageEventCtor", original);
    let ctor_id = install_ctor(vm, host, "StorageEvent", proto, storage_event_ctor_wrapper);
    let _ = registry_set(vm, host, "storageEventCtor", Value::from_object(ctor_id));
    install_data(
        vm,
        host,
        ctor_id,
        "length",
        Value::from_i32(1),
        false,
        false,
        true,
    );
    let name_val = str_value(vm, "StorageEvent");
    install_data(vm, host, ctor_id, "name", name_val, false, false, true);
    install_storage_method(
        vm,
        host,
        proto,
        "initStorageEvent",
        storage_event_init_storage_event,
        1,
    );
}

// ---------------------------------------------------------------------------
// Iframe window accessors
// ---------------------------------------------------------------------------

fn hidden_proto_id(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(|value| value.as_object())
}

fn iframe_local_storage_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    window_local_storage_get(vm, host, this, args)
}

fn iframe_session_storage_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    window_session_storage_get(vm, host, this, args)
}

fn iframe_storage_ctor_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(global_value(vm, "Storage"))
}

fn iframe_storage_event_ctor_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(global_value(vm, "StorageEvent"))
}

fn install_storage_iframe(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(proto) = hidden_proto_id(vm, "__ks_iframe_window_proto") else {
        return;
    };
    install_accessor(
        vm,
        host,
        proto,
        "localStorage",
        Some(iframe_local_storage_get),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "sessionStorage",
        Some(iframe_session_storage_get),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "Storage",
        Some(iframe_storage_ctor_get),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "StorageEvent",
        Some(iframe_storage_event_ctor_get),
        None,
    );
}

pub(super) fn install_storage(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.storage = Some(proto));
    install_ctor(vm, host, "Storage", proto, illegal_constructor);
    install_storage_method(vm, host, proto, "getItem", storage_get_item, 1);
    install_storage_method(vm, host, proto, "setItem", storage_set_item, 2);
    install_storage_method(vm, host, proto, "removeItem", storage_remove_item, 1);
    install_storage_method(vm, host, proto, "clear", storage_clear, 0);
    install_storage_method(vm, host, proto, "key", storage_key, 1);
    install_accessor(vm, host, proto, "length", Some(storage_length_getter), None);
    let tag = str_value(vm, "Storage");
    install_symbol_data(vm, host, proto, "toStringTag", tag);

    let Ok(local_proxy) = create_storage_proxy(vm, host, proto, false) else {
        return;
    };
    let Ok(session_proxy) = create_storage_proxy(vm, host, proto, true) else {
        return;
    };
    with_state_mut(|s| {
        s.local_storage_obj = Some(local_proxy);
        s.session_storage_obj = Some(session_proxy);
    });
    let global = global_object_id(vm);
    install_accessor(
        vm,
        host,
        global,
        "localStorage",
        Some(window_local_storage_get),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "sessionStorage",
        Some(window_session_storage_get),
        None,
    );

    let atom = vm.intern("storageEventDeliver");
    let deliver = vm.register_native(atom, storage_event_deliver);
    let _ = registry_set(vm, host, "storageEventDeliver", deliver);
    install_storage_event_override(vm, host);
    install_storage_iframe(vm, host);
}

/// Mirrors the storage getters on `Window.prototype`; the page can delete the global ones.
pub(super) fn install_storage_proto_accessors(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Ok(Some(proto)) = proto_of_global(vm, host, "Window") else {
        return;
    };
    install_accessor(
        vm,
        host,
        proto,
        "localStorage",
        Some(window_local_storage_get),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "sessionStorage",
        Some(window_session_storage_get),
        None,
    );
}
