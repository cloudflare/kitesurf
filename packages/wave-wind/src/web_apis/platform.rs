// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `performance`, `crypto`, `console` and `customElements` bindings.

use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, get_property, is_callable, set_element, set_property};

use crate::state::{
    install_ctor, install_data, install_method, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::strings::with_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, get_hidden, get_prop_named,
    get_prop_str, global_object_id, illegal_constructor, json_stringify, new_object_with_proto,
    opt_string, promise_resolve, set_hidden, str_value, this_obj, to_bool, value_to_number,
    value_to_string,
};

// ---------------------------------------------------------------------------
// performance, crypto, console, customElements
// ---------------------------------------------------------------------------

/// Virtual high-resolution clock step, in milliseconds (5 microseconds).
const PERF_CLOCK_STEP_MS: f64 = 0.005;

fn next_perf_time() -> f64 {
    with_state_mut(|s| {
        s.timers.now_ms += PERF_CLOCK_STEP_MS;
        s.timers.now_ms
    })
}

fn notify_performance_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, entry: Value) {
    let global = Value::from_object(global_object_id(vm));
    let Ok(hook) = get_prop_named(vm, host, global, "__ksNotifyPerformanceEntry") else {
        return;
    };
    if is_callable(vm, hook) {
        let _ = vm.call_value(hook, Value::UNDEFINED, &[entry], host);
    }
}

pub(super) fn performance_now(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(next_perf_time()))
}

pub(super) fn perf_entries_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let existing = get_hidden(vm, host, obj, "__ks_entries")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let array = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_entries", array)?;
    Ok(array)
}

fn define_visible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, true, true);
}

pub(super) fn make_perf_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    entry_type: &str,
    start_time: f64,
    duration: f64,
) -> Value {
    let obj = new_object_with_proto(vm, None);
    let name_val = str_value(vm, name);
    let type_val = str_value(vm, entry_type);
    define_visible(vm, host, obj, "name", name_val);
    define_visible(vm, host, obj, "entryType", type_val);
    define_visible(vm, host, obj, "startTime", Value::from_number(start_time));
    define_visible(vm, host, obj, "duration", Value::from_number(duration));
    Value::from_object(obj)
}

pub(super) fn performance_mark(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let now = next_perf_time();
    let entry = make_perf_entry(vm, host, &name, "mark", now, 0.0);
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    set_element(vm, host, entries, Value::from_i32(len as i32), entry, false)?;
    notify_performance_entry(vm, host, entry);
    Ok(entry)
}

pub(super) fn find_mark_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: &str,
) -> Option<f64> {
    let len = array_len(vm, host, entries);
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32)).ok()?;
        let entry_name = get_prop_named(vm, host, entry, "name").ok()?;
        if value_to_string(vm, host, entry_name).ok().as_deref() == Some(name) {
            let start = get_prop_named(vm, host, entry, "startTime").ok()?;
            return value_to_number(vm, host, start).ok();
        }
    }
    None
}

pub(super) fn performance_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let entries = perf_entries_array(vm, host, this)?;
    let now = next_perf_time();
    let start_arg = arg(args, 1);
    let end_arg = arg(args, 2);
    let start = if start_arg.is_string() {
        let text = value_to_string(vm, host, start_arg)?;
        find_mark_time(vm, host, entries, &text).unwrap_or(0.0)
    } else if start_arg.is_undefined() {
        0.0
    } else {
        value_to_number(vm, host, start_arg).unwrap_or(0.0)
    };
    let end = if end_arg.is_string() {
        let text = value_to_string(vm, host, end_arg)?;
        find_mark_time(vm, host, entries, &text).unwrap_or(now)
    } else if end_arg.is_undefined() {
        now
    } else {
        value_to_number(vm, host, end_arg).unwrap_or(now)
    };
    let duration = (end - start).max(0.0);
    let entry = make_perf_entry(vm, host, &name, "measure", start, duration);
    let len = array_len(vm, host, entries);
    set_element(vm, host, entries, Value::from_i32(len as i32), entry, false)?;
    notify_performance_entry(vm, host, entry);
    Ok(entry)
}

pub(super) fn performance_get_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    perf_entries_array(vm, host, this)
}

pub(super) fn filter_perf_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name_filter: Option<String>,
    type_filter: Option<String>,
) -> Result<Value, JsError> {
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    let mut out = Vec::new();
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        if let Some(ref want_name) = name_filter {
            let entry_name = get_prop_str(vm, host, entry, "name");
            if entry_name != *want_name {
                continue;
            }
        }
        if let Some(ref want_type) = type_filter {
            let entry_type = get_prop_str(vm, host, entry, "entryType");
            if entry_type != *want_type {
                continue;
            }
        }
        out.push(entry);
    }
    Ok(make_js_array(vm, host, &out, None))
}

pub(super) fn performance_get_entries_by_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let entry_type = opt_string(vm, host, args, 1)?;
    filter_perf_entries(vm, host, this, Some(name), entry_type)
}

pub(super) fn performance_get_entries_by_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let entry_type = arg_string(vm, host, args, 0)?;
    filter_perf_entries(vm, host, this, None, Some(entry_type))
}

pub(super) fn performance_clear_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    entry_type: &str,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name_filter = opt_string(vm, host, args, 0)?;
    let entries = perf_entries_array(vm, host, this)?;
    let len = array_len(vm, host, entries);
    let mut kept = Vec::new();
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        let kind = get_prop_str(vm, host, entry, "entryType");
        let name = get_prop_str(vm, host, entry, "name");
        let remove = kind == entry_type && name_filter.as_ref().is_none_or(|want| name == *want);
        if !remove {
            kept.push(entry);
        }
    }
    let array = make_js_array(vm, host, &kept, None);
    set_hidden(vm, host, obj, "__ks_entries", array)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn performance_clear_marks(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    performance_clear_entries(vm, host, this, args, "mark")
}

pub(super) fn performance_clear_measures(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    performance_clear_entries(vm, host, this, args, "measure")
}

pub(super) fn performance_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

const PERFORMANCE_TIMING_FIELDS: [&str; 21] = [
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

fn make_timing_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let timing = new_object_with_proto(vm, None);
    for name in PERFORMANCE_TIMING_FIELDS {
        define_visible(vm, host, timing, name, Value::from_i32(0));
    }
    Value::from_object(timing)
}

pub(super) fn performance_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let time_origin = get_prop_named(vm, host, Value::from_object(obj), "timeOrigin")?;
    let navigation = new_object_with_proto(vm, None);
    define_visible(vm, host, navigation, "type", Value::from_i32(0));
    define_visible(vm, host, navigation, "redirectCount", Value::from_i32(0));
    let timing = make_timing_json(vm, host);
    let out = new_object_with_proto(vm, None);
    define_visible(vm, host, out, "timeOrigin", time_origin);
    define_visible(vm, host, out, "timing", timing);
    define_visible(vm, host, out, "navigation", Value::from_object(navigation));
    Ok(Value::from_object(out))
}

pub(super) fn install_performance(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Performance", proto, illegal_constructor);
    install_method(vm, host, proto, "now", performance_now);
    install_method(vm, host, proto, "mark", performance_mark);
    install_method(vm, host, proto, "measure", performance_measure);
    install_method(vm, host, proto, "getEntries", performance_get_entries);
    install_method(
        vm,
        host,
        proto,
        "getEntriesByName",
        performance_get_entries_by_name,
    );
    install_method(
        vm,
        host,
        proto,
        "getEntriesByType",
        performance_get_entries_by_type,
    );
    install_method(vm, host, proto, "clearMarks", performance_clear_marks);
    install_method(vm, host, proto, "clearMeasures", performance_clear_measures);
    install_method(vm, host, proto, "clearResourceTimings", performance_noop);
    install_method(
        vm,
        host,
        proto,
        "setResourceTimingBufferSize",
        performance_noop,
    );
    install_method(vm, host, proto, "toJSON", performance_to_json);
    let perf = new_object_with_proto(vm, Some(proto));
    define_prop(vm, host, perf, "timeOrigin", Value::from_f64(0.0));
    let entries = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, perf, "__ks_entries", entries);
    let timing = new_object_with_proto(vm, None);
    for name in PERFORMANCE_TIMING_FIELDS {
        define_prop(vm, host, timing, name, Value::from_i32(0));
    }
    define_prop(vm, host, perf, "timing", Value::from_object(timing));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "performance",
        Value::from_object(perf),
        true,
        true,
        true,
    );
}

pub(super) fn crypto_get_random_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    if !target.is_object() {
        return Err(type_error("getRandomValues requires a typed array"));
    }
    let len = array_len(vm, host, target);
    if len > 65536 {
        return Err(JsError::new(ErrorKind::RangeError, "QuotaExceededError"));
    }
    for i in 0..len {
        let r = with_state_mut(|s| s.next_random_u64());
        let value = (r & 0xFFFF_FFFF) as f64;
        set_element(
            vm,
            host,
            target,
            Value::from_i32(i as i32),
            Value::from_number(value),
            false,
        )?;
    }
    Ok(target)
}

pub(super) fn crypto_random_uuid(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let a = with_state_mut(|s| s.next_random_u64());
    let b = with_state_mut(|s| s.next_random_u64());
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let text = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    );
    Ok(str_value(vm, &text))
}

pub(super) fn install_crypto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Crypto", proto, illegal_constructor);
    install_method(vm, host, proto, "getRandomValues", crypto_get_random_values);
    install_method(vm, host, proto, "randomUUID", crypto_random_uuid);
    let crypto = new_object_with_proto(vm, Some(proto));
    let subtle = new_object_with_proto(vm, None);
    define_prop(vm, host, crypto, "subtle", Value::from_object(subtle));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "crypto",
        Value::from_object(crypto),
        true,
        true,
        true,
    );
}

// console

pub(super) fn format_console_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> String {
    if value.is_string() || value.is_number() || value.is_bool() || value.is_nullish() {
        return with_js_str(vm, value, |s| s.to_owned());
    }
    if value.is_object()
        && let Some(text) = json_stringify(vm, host, value)
    {
        return text;
    }
    value_to_string(vm, host, value).unwrap_or_default()
}

pub(super) fn format_console_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> String {
    let mut out = String::new();
    for (i, &value) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format_console_value(vm, host, value));
    }
    out
}

const CONSOLE_LEVELS: [&str; 11] = [
    "log",
    "info",
    "debug",
    "warn",
    "error",
    "trace",
    "group",
    "groupCollapsed",
    "table",
    "dir",
    "dirxml",
];

pub(super) fn console_record(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let level = CONSOLE_LEVELS.get(magic as usize).copied().unwrap_or("log");
    let line = format_console_args(vm, host, args);
    with_state_mut(|s| s.push_console(level, line));
    Ok(Value::UNDEFINED)
}

pub(super) fn console_group_end(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn console_assert(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let condition = to_bool(vm, arg(args, 0));
    if !condition {
        let rest = args.get(1..).unwrap_or(&[]);
        let detail = format_console_args(vm, host, rest);
        let line = if detail.is_empty() {
            "Assertion failed".to_owned()
        } else {
            format!("Assertion failed: {detail}")
        };
        with_state_mut(|s| s.push_console("assert", line));
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn console_count(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let counts = get_hidden(vm, host, obj, "__ks_counts")?;
    let counts_obj = if let Some(id) = counts.as_object() {
        id
    } else {
        let id = new_object_with_proto(vm, None);
        set_hidden(vm, host, obj, "__ks_counts", Value::from_object(id))?;
        id
    };
    let atom = vm.intern(&label);
    let prev = get_property(vm, host, Value::from_object(counts_obj), atom)?
        .as_i32()
        .unwrap_or(0);
    let next = prev + 1;
    set_property(
        vm,
        host,
        Value::from_object(counts_obj),
        atom,
        Value::from_i32(next),
        false,
    )?;
    with_state_mut(|s| s.push_console("count", format!("{label}: {next}")));
    Ok(Value::UNDEFINED)
}

pub(super) fn console_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let timers = get_hidden(vm, host, obj, "__ks_timers")?;
    let timers_obj = if let Some(id) = timers.as_object() {
        id
    } else {
        let id = new_object_with_proto(vm, None);
        set_hidden(vm, host, obj, "__ks_timers", Value::from_object(id))?;
        id
    };
    let now = with_state(|s| s.timers.now_ms);
    let atom = vm.intern(&label);
    set_property(
        vm,
        host,
        Value::from_object(timers_obj),
        atom,
        Value::from_number(now),
        false,
    )?;
    Ok(Value::UNDEFINED)
}

pub(super) fn console_time_end(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let label = opt_string(vm, host, args, 0)?.unwrap_or_else(|| "default".to_owned());
    let timers = get_hidden(vm, host, obj, "__ks_timers")?;
    let start = if let Some(id) = timers.as_object() {
        let atom = vm.intern(&label);
        let __v = get_property(vm, host, Value::from_object(id), atom)?;
        value_to_number(vm, host, __v).unwrap_or(0.0)
    } else {
        0.0
    };
    let now = with_state(|s| s.timers.now_ms);
    let elapsed = (now - start).max(0.0);
    with_state_mut(|s| s.push_console("timeEnd", format!("{label}: {elapsed:.3}ms")));
    Ok(Value::UNDEFINED)
}

pub(super) fn console_clear(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    with_state_mut(|s| {
        s.console_logs.clear();
        s.console_entries.clear();
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn install_console_override(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let console = new_object_with_proto(vm, None);
    for (index, name) in CONSOLE_LEVELS.iter().copied().enumerate() {
        let atom = vm.intern(name);
        let func = vm.register_magic_native(atom, console_record, index as u16);
        install_data(vm, host, console, name, func, true, false, true);
    }
    install_method(vm, host, console, "groupEnd", console_group_end);
    install_method(vm, host, console, "assert", console_assert);
    install_method(vm, host, console, "count", console_count);
    install_method(vm, host, console, "time", console_time);
    install_method(vm, host, console, "timeEnd", console_time_end);
    install_method(vm, host, console, "clear", console_clear);
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "console",
        Value::from_object(console),
        true,
        false,
        true,
    );
}

// customElements

std::thread_local! {
    static PENDING_CE_UPGRADE: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn html_element_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(el) = PENDING_CE_UPGRADE.with(|cell| cell.borrow_mut().pop()) {
        return Ok(el);
    }
    if let Some(obj_id) = this.as_object() {
        let proto = vm.heap.header(obj_id).proto;
        if let Some(p) = proto {
            let p_val = Value::from_object(p);
            let ctors: Vec<(String, Value)> = with_state(|s| {
                s.custom_elements
                    .iter()
                    .map(|(k, &v)| (k.clone(), v))
                    .collect()
            });
            let matched = ctors.into_iter().find_map(|(tag, ctor)| {
                let c_proto = get_prop_named(vm, host, ctor, "prototype").ok()?;
                (c_proto == p_val).then_some(tag)
            });
            if let Some(tag) = matched {
                let node = with_state_mut(|s| {
                    s.page
                        .create_element(markup5ever::LocalName::from(tag.as_str()))
                });
                let el = with_state_mut(|s| s.wrap_node(vm, node));
                if let Some(el_id) = el.as_object() {
                    let mut header = vm.heap.header(el_id);
                    header.proto = Some(p);
                    vm.heap.set_header(el_id, &header);
                }
                return Ok(el);
            }
        }
    }
    Err(type_error("Illegal constructor"))
}

fn upgrade_element_with_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: wave_dom::NodeId,
    ctor: Value,
    prototype: Value,
    invoke_connected: bool,
) {
    let element = with_state_mut(|s| s.wrap_node(vm, node));
    if let (Some(el_id), Some(proto_id)) = (element.as_object(), prototype.as_object()) {
        let mut header = vm.heap.header(el_id);
        header.proto = Some(proto_id);
        vm.heap.set_header(el_id, &header);
    }
    let global = Value::from_object(global_object_id(vm));
    let reflect = get_prop_named(vm, host, global, "Reflect").ok();
    let construct = reflect.and_then(|r| get_prop_named(vm, host, r, "construct").ok());
    PENDING_CE_UPGRADE.with(|cell| cell.borrow_mut().push(element));
    let empty_args = crate::state::make_js_array(vm, host, &[], None);
    if let (Some(r), Some(c)) = (reflect, construct)
        && is_callable(vm, c)
    {
        let _ = vm.call_value(c, r, &[ctor, empty_args, ctor], host);
    }
    PENDING_CE_UPGRADE.with(|cell| {
        let mut stack = cell.borrow_mut();
        if stack.last().copied() == Some(element) {
            stack.pop();
        }
    });
    if invoke_connected
        && with_state(|s| s.page.is_connected(node))
        && let Ok(callback) = get_prop_named(vm, host, element, "connectedCallback")
        && is_callable(vm, callback)
    {
        let _ = vm.call_value(callback, element, &[], host);
    }
}

pub(crate) fn maybe_upgrade_custom_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: wave_dom::NodeId,
    tag: &str,
) {
    if !tag.contains('-') {
        return;
    }
    let Some(ctor) = with_state(|s| s.custom_elements.get(tag).copied()) else {
        return;
    };
    let Ok(prototype) = get_prop_named(vm, host, ctor, "prototype") else {
        return;
    };
    if prototype.is_object() {
        upgrade_element_with_ctor(vm, host, node, ctor, prototype, false);
    }
}

pub(super) fn custom_elements_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let ctor = arg(args, 1);
    if !is_callable(vm, ctor) {
        return Err(type_error("parameter 2 is not of type 'Function'"));
    }
    let prototype = get_prop_named(vm, host, ctor, "prototype")?;
    let root = with_state(|s| s.page.document_root());
    let nodes = with_state(|s| s.page.get_elements_by_tag_name(root, &name));
    with_state_mut(|s| {
        s.custom_elements.insert(name, ctor);
    });
    if !prototype.is_object() {
        return Ok(Value::UNDEFINED);
    }
    for node in nodes {
        upgrade_element_with_ctor(vm, host, node, ctor, prototype, true);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn custom_elements_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let found = with_state(|s| s.custom_elements.get(&name).copied());
    Ok(found.unwrap_or(Value::UNDEFINED))
}

pub(super) fn custom_elements_get_name(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ctor = arg(args, 0);
    let found = with_state(|s| {
        s.custom_elements
            .iter()
            .find(|&(_, &v)| v == ctor)
            .map(|(k, _)| k.clone())
    });
    Ok(match found {
        Some(name) => str_value(vm, &name),
        None => Value::NULL,
    })
}

pub(super) fn custom_elements_when_defined(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let found = with_state(|s| s.custom_elements.get(&name).copied());
    promise_resolve(vm, host, found.unwrap_or(Value::UNDEFINED))
}

pub(super) fn custom_elements_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn install_custom_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let registry_obj = new_object_with_proto(vm, None);
    install_method(vm, host, registry_obj, "define", custom_elements_define);
    install_method(vm, host, registry_obj, "get", custom_elements_get);
    install_method(vm, host, registry_obj, "getName", custom_elements_get_name);
    install_method(
        vm,
        host,
        registry_obj,
        "whenDefined",
        custom_elements_when_defined,
    );
    install_method(vm, host, registry_obj, "upgrade", custom_elements_noop);
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "customElements",
        Value::from_object(registry_obj),
        true,
        true,
        true,
    );
}
