// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `performance`, `crypto`, `console` and `customElements` bindings.

use rustc_hash::FxHashMap;
use wind::error::{ErrorKind, JsError};
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::builtins::typed_array::view::{view_parts, write_view_bytes};
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, get_element, get_property, is_callable, set_element,
    set_property,
};

use crate::state::{
    install_ctor, install_data, install_method, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dom_exception::{make_dom_exception, throw_dom_exception};
use super::encoding::structured_clone_inner;
use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, get_hidden, get_hidden_node,
    get_prop_named, get_prop_str, global_object_id, global_value, illegal_constructor,
    json_stringify, new_object_with_proto, opt_string, proto_of_global, promise_reject,
    promise_resolve, set_hidden, set_prop_named, str_value, this_obj, to_bool, unwrap_node_arg,
    value_to_number, value_to_string,
};

// ---------------------------------------------------------------------------
// performance, crypto, console, customElements
// ---------------------------------------------------------------------------

/// Virtual high-resolution clock step in milliseconds (125 microseconds).
pub(super) const PERF_CLOCK_STEP_MS: f64 = 0.125;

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

// Direct navigations leave unload, redirect and secure-connection timings empty.
const TIMING_EMPTY_AFTER_LOAD: [usize; 5] = [1, 2, 3, 4, 10];

struct MeasureOptions {
    start: Option<Value>,
    end: Option<Value>,
    duration: Option<Value>,
    detail: Option<Value>,
}

impl MeasureOptions {
    fn has_members(&self) -> bool {
        self.start.is_some()
            || self.end.is_some()
            || self.duration.is_some()
            || self.detail.is_some()
    }
}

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

fn define_visible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, true, true);
}

fn define_function_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    func: Value,
    name: &str,
    length: u32,
) {
    let Some(id) = func.as_object() else {
        return;
    };
    let name_value = str_value(vm, name);
    install_data(vm, host, id, "name", name_value, false, false, true);
    install_data(
        vm,
        host,
        id,
        "length",
        Value::from_i32(length as i32),
        false,
        false,
        true,
    );
}

fn install_perf_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    length: u32,
    func: NativeFnPtr,
) {
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    define_function_meta(vm, host, value, name, length);
    install_data(vm, host, target, name, value, true, true, true);
}

fn install_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    getter: Value,
) {
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: None,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(target), key, &desc);
}

fn require_perf(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<ObjectId, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    Ok(obj)
}

fn perf_entries_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden(vm, host, obj, "__ks_entries")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let array = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_entries", array)?;
    Ok(array)
}

fn perf_global_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<ObjectId> {
    if let Some(id) = global_value(vm, "performance").as_object() {
        return Some(id);
    }
    let global = Value::from_object(global_object_id(vm));
    get_prop_named(vm, host, global, "performance")
        .ok()
        .and_then(|value| value.as_object())
}

fn read_date_base(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<f64> {
    let global = Value::from_object(global_object_id(vm));
    let value = get_prop_named(vm, host, global, "__ksDateBase").ok()?;
    let number = value.as_f64().or_else(|| value.as_i32().map(f64::from))?;
    (number.is_finite() && number > 0.0).then_some(number)
}

fn date_base_fallback(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, now: f64) -> f64 {
    let date = global_value(vm, "Date");
    if date.is_object()
        && let Ok(now_fn) = get_prop_named(vm, host, date, "now")
        && is_callable(vm, now_fn)
        && let Ok(value) = vm.call_value(now_fn, date, &[], host)
        && let Some(number) = value.as_f64()
        && number.is_finite()
        && number > now
        && number > 0.0
    {
        return number - now;
    }
    1.0 + now
}

fn perf_time_origin(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, perf: ObjectId) -> f64 {
    if let Ok(cached) = get_hidden(vm, host, perf, "__ks_time_origin")
        && let Some(value) = cached.as_f64()
        && value.is_finite()
        && value > 0.0
    {
        return value;
    }
    let now = with_state(|s| s.timers.now_ms);
    let base = read_date_base(vm, host).unwrap_or_else(|| date_base_fallback(vm, host, now));
    let _ = set_hidden(vm, host, perf, "__ks_time_origin", Value::from_number(base));
    base
}

fn perf_timing_offset(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, timing: ObjectId) -> f64 {
    if let Ok(cached) = get_hidden(vm, host, timing, "__ks_timing_offset")
        && let Some(value) = cached.as_f64()
    {
        return value;
    }
    let offset = with_state(|s| s.timers.now_ms).max(1.0);
    let _ = set_hidden(
        vm,
        host,
        timing,
        "__ks_timing_offset",
        Value::from_number(offset),
    );
    offset
}

fn timing_attr_value_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    timing: ObjectId,
    index: usize,
) -> f64 {
    let base = perf_global_object(vm, host)
        .map(|perf| perf_time_origin(vm, host, perf))
        .unwrap_or(1.0);
    if index == 0 {
        return base;
    }
    if with_state(|s| s.ready_state) == "loading" {
        return 0.0;
    }
    if TIMING_EMPTY_AFTER_LOAD.contains(&index) {
        return 0.0;
    }
    base + perf_timing_offset(vm, host, timing)
}

fn timing_attr_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf_timing")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    let value = timing_attr_value_at(vm, host, obj, magic as usize);
    Ok(Value::from_number(value))
}

fn write_timing_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, out: ObjectId, timing: ObjectId) {
    for (index, name) in PERFORMANCE_TIMING_FIELDS.iter().enumerate() {
        let value = timing_attr_value_at(vm, host, timing, index);
        define_visible(vm, host, out, name, Value::from_number(value));
    }
}

fn performance_timing_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf_timing")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    let out = new_object_with_proto(vm, None);
    write_timing_json(vm, host, out, obj);
    Ok(Value::from_object(out))
}

fn make_timing_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> ObjectId {
    let timing = new_object_with_proto(vm, None);
    define_hidden(vm, host, timing, "__ks_perf_timing", Value::TRUE);
    for (index, name) in PERFORMANCE_TIMING_FIELDS.iter().enumerate() {
        let atom = vm.intern(name);
        let getter = vm.register_magic_native(atom, timing_attr_get, index as u16);
        let getter_name = format!("get {name}");
        define_function_meta(vm, host, getter, &getter_name, 0);
        install_getter(vm, host, timing, name, getter);
    }
    install_perf_method(vm, host, timing, "toJSON", 0, performance_timing_to_json);
    timing
}

fn make_navigation_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let navigation = new_object_with_proto(vm, None);
    define_visible(vm, host, navigation, "type", Value::from_i32(0));
    define_visible(vm, host, navigation, "redirectCount", Value::from_i32(0));
    Value::from_object(navigation)
}

fn performance_navigation_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf_nav")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    Ok(make_navigation_json(vm, host))
}

fn make_navigation_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> ObjectId {
    let navigation = new_object_with_proto(vm, None);
    define_hidden(vm, host, navigation, "__ks_perf_nav", Value::TRUE);
    define_visible(vm, host, navigation, "type", Value::from_i32(0));
    define_visible(vm, host, navigation, "redirectCount", Value::from_i32(0));
    install_perf_method(
        vm,
        host,
        navigation,
        "toJSON",
        0,
        performance_navigation_to_json,
    );
    navigation
}

fn performance_time_origin_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    Ok(Value::from_number(perf_time_origin(vm, host, perf)))
}

fn performance_detail_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf_entry")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    let detail = get_hidden(vm, host, obj, "__ks_detail")?;
    Ok(if detail.is_undefined() {
        Value::NULL
    } else {
        detail
    })
}

fn performance_entry_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_perf_entry")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    let out = new_object_with_proto(vm, None);
    for name in ["name", "entryType", "startTime", "duration"] {
        let value = get_prop_named(vm, host, Value::from_object(obj), name)?;
        define_visible(vm, host, out, name, value);
    }
    Ok(Value::from_object(out))
}

pub(super) fn performance_now(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    require_perf(vm, host, this)?;
    Ok(Value::from_number(next_perf_time()))
}

fn clone_detail(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Value, JsError> {
    if value.is_undefined() || value.is_null() {
        return Ok(Value::NULL);
    }
    let mut seen = FxHashMap::default();
    structured_clone_inner(vm, host, value, &mut seen)
}

fn check_non_negative(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    message: &str,
) -> Result<f64, JsError> {
    let number = value_to_number(vm, host, value)?;
    if !number.is_finite() || number < 0.0 {
        return Err(type_error(message));
    }
    Ok(number)
}

fn parse_mark_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    opt: Value,
) -> Result<(f64, Value), JsError> {
    if opt.is_undefined() || opt.is_null() {
        return Ok((next_perf_time(), Value::NULL));
    }
    if !opt.is_object() {
        return Err(type_error("markOptions must be an object"));
    }
    let start_value = get_prop_named(vm, host, opt, "startTime")?;
    let detail_value = get_prop_named(vm, host, opt, "detail")?;
    let start = if start_value.is_undefined() {
        next_perf_time()
    } else {
        check_non_negative(vm, host, start_value, "startTime must be non-negative")?
    };
    let detail = clone_detail(vm, host, detail_value)?;
    Ok((start, detail))
}

fn make_perf_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    entry_type: &str,
    start_time: f64,
    duration: f64,
    detail: Value,
) -> Value {
    let proto_name = if entry_type == "mark" {
        "PerformanceMark"
    } else {
        "PerformanceMeasure"
    };
    let proto = proto_of_global(vm, host, proto_name).ok().flatten();
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, "__ks_perf_entry", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_detail", detail);
    let name_value = str_value(vm, name);
    let type_value = str_value(vm, entry_type);
    define_visible(vm, host, obj, "name", name_value);
    define_visible(vm, host, obj, "entryType", type_value);
    define_visible(vm, host, obj, "startTime", Value::from_number(start_time));
    define_visible(vm, host, obj, "duration", Value::from_number(duration));
    Value::from_object(obj)
}

fn build_mark(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    opt: Value,
) -> Result<Value, JsError> {
    let (start, detail) = parse_mark_options(vm, host, opt)?;
    Ok(make_perf_entry(vm, host, name, "mark", start, 0.0, detail))
}

fn performance_mark_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let constructed = this
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
    if !constructed {
        return Err(type_error(
            "Failed to construct 'PerformanceMark': Please use the 'new' operator.",
        ));
    }
    if args.is_empty() {
        return Err(type_error(
            "Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.",
        ));
    }
    let name = value_to_string(vm, host, args[0])?;
    build_mark(vm, host, &name, arg(args, 1))
}

fn append_perf_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    perf: ObjectId,
    entry: Value,
) -> Result<(), JsError> {
    let entries = perf_entries_for(vm, host, perf)?;
    let len = array_len(vm, host, entries);
    set_element(vm, host, entries, Value::from_i32(len as i32), entry, false)?;
    Ok(())
}

pub(super) fn performance_mark(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'mark' on 'Performance': 1 argument required.",
        ));
    }
    let name = value_to_string(vm, host, args[0])?;
    let legacy = args.len() < 2 || args[1].is_undefined();
    if legacy && PERFORMANCE_TIMING_FIELDS.contains(&name.as_str()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Invalid mark name",
        ));
    }
    let entry = build_mark(vm, host, &name, arg(args, 1))?;
    append_perf_entry(vm, host, perf, entry)?;
    notify_performance_entry(vm, host, entry);
    Ok(entry)
}

fn find_mark_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: &str,
) -> Option<f64> {
    let len = array_len(vm, host, entries);
    for i in (0..len).rev() {
        let Ok(entry) = get_element(vm, host, entries, Value::from_i32(i as i32)) else {
            continue;
        };
        if get_prop_str(vm, host, entry, "entryType") != "mark"
            || get_prop_str(vm, host, entry, "name") != name
        {
            continue;
        }
        let start = get_prop_named(vm, host, entry, "startTime").ok()?;
        return value_to_number(vm, host, start).ok();
    }
    None
}

fn resolve_timing_mark(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: usize,
) -> Result<f64, JsError> {
    let perf = perf_global_object(vm, host).ok_or_else(|| type_error("Illegal invocation"))?;
    let timing_value = get_hidden(vm, host, perf, "__ks_timing")?;
    let timing = timing_value
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = timing_attr_value_at(vm, host, timing, index);
    if value == 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidAccessError",
            "The timing attribute is empty",
        ));
    }
    let origin = timing_attr_value_at(vm, host, timing, 0);
    Ok(value - origin)
}

fn resolve_mark_or_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: &str,
) -> Result<f64, JsError> {
    if let Some(index) = PERFORMANCE_TIMING_FIELDS
        .iter()
        .position(|field| *field == name)
    {
        return resolve_timing_mark(vm, host, index);
    }
    if let Some(time) = find_mark_time(vm, host, entries, name) {
        return Ok(time);
    }
    Err(throw_dom_exception(
        vm,
        host,
        "SyntaxError",
        "The mark does not exist",
    ))
}

fn resolve_option_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    value: Value,
) -> Result<f64, JsError> {
    if value.as_i32().is_some() || value.as_f64().is_some() {
        return check_non_negative(vm, host, value, "timestamp must be non-negative");
    }
    let name = value_to_string(vm, host, value)?;
    resolve_mark_or_timing(vm, host, entries, &name)
}

fn legacy_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    start_mark: Option<String>,
    end_mark: Option<Value>,
) -> Result<(f64, f64, Value), JsError> {
    let start = match start_mark {
        None => 0.0,
        Some(name) => resolve_mark_or_timing(vm, host, entries, &name)?,
    };
    let end = match end_mark {
        Some(value) if !value.is_null() => {
            let name = value_to_string(vm, host, value)?;
            resolve_mark_or_timing(vm, host, entries, &name)?
        }
        _ => next_perf_time(),
    };
    Ok((start, end - start, Value::NULL))
}

fn optional_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Option<Value>, JsError> {
    let value = get_prop_named(vm, host, obj, name)?;
    Ok((!value.is_undefined()).then_some(value))
}

fn read_measure_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    opt: Value,
) -> Result<MeasureOptions, JsError> {
    Ok(MeasureOptions {
        start: optional_member(vm, host, opt, "start")?,
        end: optional_member(vm, host, opt, "end")?,
        duration: optional_member(vm, host, opt, "duration")?,
        detail: optional_member(vm, host, opt, "detail")?,
    })
}

fn options_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    opts: MeasureOptions,
    end_mark_given: bool,
) -> Result<(f64, f64, Value), JsError> {
    if end_mark_given {
        return Err(type_error(
            "endMark must not be provided with PerformanceMeasureOptions",
        ));
    }
    if opts.start.is_none() && opts.end.is_none() {
        return Err(type_error(
            "One of options.start or options.end is required",
        ));
    }
    if opts.start.is_some() && opts.end.is_some() && opts.duration.is_some() {
        return Err(type_error(
            "start, end and duration cannot all be specified",
        ));
    }
    let detail = match opts.detail {
        Some(value) => clone_detail(vm, host, value)?,
        None => Value::NULL,
    };
    let start_time = match opts.start {
        Some(value) => Some(resolve_option_time(vm, host, entries, value)?),
        None => None,
    };
    let end_time = match opts.end {
        Some(value) => Some(resolve_option_time(vm, host, entries, value)?),
        None => None,
    };
    let duration = match opts.duration {
        Some(value) => Some(check_non_negative(
            vm,
            host,
            value,
            "duration must be non-negative",
        )?),
        None => None,
    };
    if let Some(duration) = duration {
        let start = start_time
            .or_else(|| end_time.map(|end| end - duration))
            .unwrap_or(0.0);
        return Ok((start, duration, detail));
    }
    let start = start_time.unwrap_or(0.0);
    let end = match end_time {
        Some(time) => time,
        None => next_perf_time(),
    };
    Ok((start, end - start, detail))
}

fn resolve_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    args: &[Value],
) -> Result<(f64, f64, Value), JsError> {
    let opt = arg(args, 1);
    let end_mark = args.get(2).copied().filter(|value| !value.is_undefined());
    if opt.is_undefined() || opt.is_null() {
        return legacy_measure(vm, host, entries, None, end_mark);
    }
    if !opt.is_object() {
        let name = value_to_string(vm, host, opt)?;
        return legacy_measure(vm, host, entries, Some(name), end_mark);
    }
    let opts = read_measure_options(vm, host, opt)?;
    if !opts.has_members() {
        return legacy_measure(vm, host, entries, None, end_mark);
    }
    options_measure(vm, host, entries, opts, end_mark.is_some())
}

pub(super) fn performance_measure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'measure' on 'Performance': 1 argument required.",
        ));
    }
    let name = value_to_string(vm, host, args[0])?;
    let entries = perf_entries_for(vm, host, perf)?;
    let (start, duration, detail) = resolve_measure(vm, host, entries, args)?;
    let entry = make_perf_entry(vm, host, &name, "measure", start, duration, detail);
    append_perf_entry(vm, host, perf, entry)?;
    notify_performance_entry(vm, host, entry);
    Ok(entry)
}

fn collect_sorted_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: Option<&str>,
    entry_type: Option<&str>,
) -> Result<Vec<Value>, JsError> {
    let len = array_len(vm, host, entries);
    let mut items: Vec<(f64, usize, Value)> = Vec::new();
    for i in 0..len {
        let entry = get_element(vm, host, entries, Value::from_i32(i as i32))?;
        if let Some(want) = name
            && get_prop_str(vm, host, entry, "name") != want
        {
            continue;
        }
        if let Some(want) = entry_type
            && get_prop_str(vm, host, entry, "entryType") != want
        {
            continue;
        }
        let start = get_prop_named(vm, host, entry, "startTime")
            .ok()
            .and_then(|value| value_to_number(vm, host, value).ok())
            .unwrap_or(0.0);
        items.push((start, i, entry));
    }
    items.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    Ok(items.into_iter().map(|item| item.2).collect())
}

pub(super) fn performance_get_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    let entries = perf_entries_for(vm, host, perf)?;
    let out = collect_sorted_entries(vm, host, entries, None, None)?;
    Ok(make_js_array(vm, host, &out, None))
}

fn filter_perf_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entries: Value,
    name: Option<&str>,
    entry_type: Option<&str>,
) -> Result<Value, JsError> {
    let out = collect_sorted_entries(vm, host, entries, name, entry_type)?;
    Ok(make_js_array(vm, host, &out, None))
}

pub(super) fn performance_get_entries_by_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'getEntriesByName' on 'Performance': 1 argument required.",
        ));
    }
    let name = value_to_string(vm, host, args[0])?;
    let entry_type = if args.len() > 1 && !args[1].is_undefined() {
        Some(value_to_string(vm, host, args[1])?)
    } else {
        None
    };
    let perf = require_perf(vm, host, this)?;
    let entries = perf_entries_for(vm, host, perf)?;
    filter_perf_entries(vm, host, entries, Some(&name), entry_type.as_deref())
}

pub(super) fn performance_get_entries_by_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'getEntriesByType' on 'Performance': 1 argument required.",
        ));
    }
    let entry_type = value_to_string(vm, host, args[0])?;
    let perf = require_perf(vm, host, this)?;
    let entries = perf_entries_for(vm, host, perf)?;
    filter_perf_entries(vm, host, entries, None, Some(&entry_type))
}

pub(super) fn performance_clear_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    entry_type: &str,
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    let name_filter = if args.is_empty() || args[0].is_undefined() {
        None
    } else {
        Some(value_to_string(vm, host, args[0])?)
    };
    let entries = perf_entries_for(vm, host, perf)?;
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
    set_hidden(vm, host, perf, "__ks_entries", array)?;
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

pub(super) fn performance_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let perf = require_perf(vm, host, this)?;
    let timing_value = get_hidden(vm, host, perf, "__ks_timing")?;
    let timing = timing_value
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let out = new_object_with_proto(vm, None);
    let origin = perf_time_origin(vm, host, perf);
    define_visible(vm, host, out, "timeOrigin", Value::from_number(origin));
    let timing_json = new_object_with_proto(vm, None);
    write_timing_json(vm, host, timing_json, timing);
    define_visible(vm, host, out, "timing", Value::from_object(timing_json));
    let navigation_json = make_navigation_json(vm, host);
    define_visible(vm, host, out, "navigation", navigation_json);
    Ok(Value::from_object(out))
}

pub(super) fn install_performance(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let entry_proto = make_proto(vm, None);
    let mark_proto = make_proto(vm, Some(entry_proto));
    let measure_proto = make_proto(vm, Some(entry_proto));
    install_perf_method(
        vm,
        host,
        entry_proto,
        "toJSON",
        0,
        performance_entry_to_json,
    );
    let entry_ctor = install_ctor(
        vm,
        host,
        "PerformanceEntry",
        entry_proto,
        illegal_constructor,
    );
    define_function_meta(
        vm,
        host,
        Value::from_object(entry_ctor),
        "PerformanceEntry",
        0,
    );
    let mark_ctor = install_ctor(
        vm,
        host,
        "PerformanceMark",
        mark_proto,
        performance_mark_ctor,
    );
    define_function_meta(
        vm,
        host,
        Value::from_object(mark_ctor),
        "PerformanceMark",
        1,
    );
    let measure_ctor = install_ctor(
        vm,
        host,
        "PerformanceMeasure",
        measure_proto,
        illegal_constructor,
    );
    define_function_meta(
        vm,
        host,
        Value::from_object(measure_ctor),
        "PerformanceMeasure",
        0,
    );
    set_ctor_parent(vm, mark_ctor, entry_ctor);
    set_ctor_parent(vm, measure_ctor, entry_ctor);
    for name in [
        "PerformanceNavigationTiming",
        "PerformanceResourceTiming",
        "PerformancePaintTiming",
    ] {
        let subtype_proto = make_proto(vm, Some(entry_proto));
        let subtype_ctor = install_ctor(vm, host, name, subtype_proto, illegal_constructor);
        define_function_meta(vm, host, Value::from_object(subtype_ctor), name, 0);
        set_ctor_parent(vm, subtype_ctor, entry_ctor);
    }
    let detail_atom = vm.intern("detail");
    let detail_getter = vm.register_native(detail_atom, performance_detail_get);
    define_function_meta(vm, host, detail_getter, "get detail", 0);
    install_getter(vm, host, mark_proto, "detail", detail_getter);
    install_getter(vm, host, measure_proto, "detail", detail_getter);

    let event_target_proto = proto_of_global(vm, host, "EventTarget").ok().flatten();
    let proto = make_proto(vm, event_target_proto);
    let perf_ctor = install_ctor(vm, host, "Performance", proto, illegal_constructor);
    define_function_meta(vm, host, Value::from_object(perf_ctor), "Performance", 0);
    if let Some(event_target_ctor) = global_value(vm, "EventTarget").as_object() {
        set_ctor_parent(vm, perf_ctor, event_target_ctor);
    }
    install_perf_method(vm, host, proto, "now", 0, performance_now);
    install_perf_method(vm, host, proto, "mark", 1, performance_mark);
    install_perf_method(vm, host, proto, "measure", 1, performance_measure);
    install_perf_method(vm, host, proto, "getEntries", 0, performance_get_entries);
    install_perf_method(
        vm,
        host,
        proto,
        "getEntriesByName",
        1,
        performance_get_entries_by_name,
    );
    install_perf_method(
        vm,
        host,
        proto,
        "getEntriesByType",
        1,
        performance_get_entries_by_type,
    );
    install_perf_method(vm, host, proto, "clearMarks", 0, performance_clear_marks);
    install_perf_method(
        vm,
        host,
        proto,
        "clearMeasures",
        0,
        performance_clear_measures,
    );
    install_perf_method(vm, host, proto, "clearResourceTimings", 0, performance_noop);
    install_perf_method(
        vm,
        host,
        proto,
        "setResourceTimingBufferSize",
        1,
        performance_noop,
    );
    install_perf_method(vm, host, proto, "toJSON", 0, performance_to_json);
    let origin_atom = vm.intern("timeOrigin");
    let origin_getter = vm.register_native(origin_atom, performance_time_origin_get);
    define_function_meta(vm, host, origin_getter, "get timeOrigin", 0);
    install_getter(vm, host, proto, "timeOrigin", origin_getter);

    let perf = new_object_with_proto(vm, Some(proto));
    define_hidden(vm, host, perf, "__ks_perf", Value::TRUE);
    let entries = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, perf, "__ks_entries", entries);
    let timing = make_timing_object(vm, host);
    define_hidden(vm, host, perf, "__ks_timing", Value::from_object(timing));
    define_prop(vm, host, perf, "timing", Value::from_object(timing));
    let navigation = make_navigation_object(vm, host);
    define_prop(vm, host, perf, "navigation", Value::from_object(navigation));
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
    install_data(
        vm,
        host,
        global,
        "crossOriginIsolated",
        Value::FALSE,
        false,
        true,
        true,
    );
}

fn set_ctor_parent(vm: &mut Vm, child: ObjectId, parent: ObjectId) {
    let mut header = vm.heap.header(child);
    header.proto = Some(parent);
    vm.heap.set_header(child, &header);
}

pub(super) fn crypto_get_random_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let Some(parts) = target.as_object().and_then(|id| view_parts(vm, id)) else {
        return Err(type_error(
            "Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.",
        ));
    };
    let Some(kind) = TypedArrayKind::from_code(parts.kind) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "TypeMismatchError",
            "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type 'DataView', which is not an integer array type.",
        ));
    };
    if kind.name().starts_with("Float") {
        return Err(throw_dom_exception(
            vm,
            host,
            "TypeMismatchError",
            &format!(
                "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type '{}', which is not an integer array type.",
                kind.name().strip_suffix("Array").unwrap_or(kind.name())
            ),
        ));
    }
    let byte_len = u64::from(parts.length) * u64::from(kind.elem_size());
    if byte_len > 65536 {
        return Err(throw_dom_exception(
            vm,
            host,
            "QuotaExceededError",
            &format!(
                "Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length ({byte_len}) exceeds the number of bytes of entropy available via this API (65536)."
            ),
        ));
    }
    if byte_len == 0 {
        return Ok(target);
    }
    let mut bytes = vec![0u8; byte_len as usize];
    if !crate::csprng_bytes(&mut bytes) {
        return Err(JsError::new(
            ErrorKind::Error,
            "cryptographic random source unavailable",
        ));
    }
    if !write_view_bytes(vm, target, 0, &bytes) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "write failed",
        ));
    }
    Ok(target)
}

pub(super) fn crypto_random_uuid(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(str_value(vm, &crate::csprng_uuid()?))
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
    static PENDING_WHEN_DEFINED_TAG: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

const FORBIDDEN_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// Matches `valid-custom-element-names.html`: DOM's relaxed element local-name production,
/// ASCII lowercase first letter, no ASCII uppercase, a hyphen, and no reserved names.
fn is_valid_custom_element_name(name: &str) -> bool {
    if FORBIDDEN_CUSTOM_ELEMENT_NAMES.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut has_hyphen = false;
    for ch in chars {
        if ch.is_ascii_uppercase() {
            return false;
        }
        if matches!(ch, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '>') {
            return false;
        }
        has_hyphen |= ch == '-';
    }
    has_hyphen
}

fn optional_str_value(vm: &mut Vm, text: Option<&str>) -> Value {
    match text {
        Some(text) => str_value(vm, text),
        None => Value::NULL,
    }
}

fn observed_attribute(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: Value, name: &str) -> bool {
    let Ok(observed) = get_prop_named(vm, host, ctor, "observedAttributes") else {
        return false;
    };
    if observed.is_nullish() || !observed.is_object() {
        return false;
    }
    let length = get_prop_named(vm, host, observed, "length")
        .ok()
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1024.0) as u32;
    for index in 0..length {
        let Ok(item) = get_prop_named(vm, host, observed, &index.to_string()) else {
            continue;
        };
        if item.is_string() && with_js_str(vm, item, |s| s == name) {
            return true;
        }
    }
    false
}

impl crate::state::WaveWindState {
    /// Runs a custom element `attributeChangedCallback` when `name` is an observed attribute.
    pub(crate) fn notify_custom_element_attribute(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        node: wave_dom::NodeId,
        name: &str,
        old_value: Option<&str>,
        new_value: Option<&str>,
        namespace: Option<&str>,
    ) {
        let found = with_state(|s| {
            if s.custom_elements.is_empty() {
                return None;
            }
            let tag: &str = s.page.local_name(node)?.as_ref();
            let ctor = *s.custom_elements.get(tag)?;
            let el_id = s.reflectors.get(node)?;
            Some((ctor, el_id))
        });
        let Some((ctor, el_id)) = found else {
            return;
        };
        let Ok(prototype) = get_prop_named(vm, host, ctor, "prototype") else {
            return;
        };
        let Some(proto_id) = prototype.as_object() else {
            return;
        };
        if vm.heap.header(el_id).proto != Some(proto_id) {
            return;
        }
        if !observed_attribute(vm, host, ctor, name) {
            return;
        }
        let element = Value::from_object(el_id);
        let Ok(callback) = get_prop_named(vm, host, element, "attributeChangedCallback") else {
            return;
        };
        if !is_callable(vm, callback) {
            return;
        }
        let args = [
            str_value(vm, name),
            optional_str_value(vm, old_value),
            optional_str_value(vm, new_value),
            optional_str_value(vm, namespace),
        ];
        let _ = vm.call_value(callback, element, &args, host);
    }
}

fn notify_upgrade_attributes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: wave_dom::NodeId) {
    let attributes: Vec<(String, String)> = with_state(|s| {
        s.page
            .attribute_names(node)
            .into_iter()
            .filter_map(|name| {
                let local = markup5ever::LocalName::from(name.as_str());
                let (_, value) = s.page.get_attribute(node, &local)?;
                Some((name, value.to_owned()))
            })
            .collect()
    });
    for (name, value) in attributes {
        crate::state::WaveWindState::notify_custom_element_attribute(
            vm,
            host,
            node,
            &name,
            None,
            Some(&value),
            None,
        );
    }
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
    let base = vm.enter_host_roots();
    vm.root_temp(ctor);
    vm.root_temp(prototype);
    let element = with_state_mut(|s| s.wrap_node(vm, node));
    vm.root_temp(element);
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
    notify_upgrade_attributes(vm, host, node);
    if invoke_connected
        && with_state(|s| s.page.is_connected(node))
        && let Ok(callback) = get_prop_named(vm, host, element, "connectedCallback")
        && is_callable(vm, callback)
    {
        let _ = vm.call_value(callback, element, &[], host);
    }
    vm.exit_host_roots(base);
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
    let Some(proto_id) = prototype.as_object() else {
        return;
    };
    let upgraded = with_state(|s| s.reflectors.get(node))
        .is_some_and(|el| vm.heap.header(el).proto == Some(proto_id));
    if upgraded {
        return;
    }
    upgrade_element_with_ctor(vm, host, node, ctor, prototype, false);
}

fn when_defined_map(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<ObjectId> {
    let registry = global_value(vm, "customElements").as_object()?;
    let map = get_hidden(vm, host, registry, "__ks_when_defined").ok()?;
    map.as_object()
}

fn resolve_when_defined(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, ctor: Value) {
    let Some(map_id) = when_defined_map(vm, host) else {
        return;
    };
    let map = Value::from_object(map_id);
    let Ok(list) = get_prop_named(vm, host, map, name) else {
        return;
    };
    if !list.is_object() {
        return;
    }
    let len = array_len(vm, host, list);
    for index in 0..len {
        let Ok(resolve) = get_element(vm, host, list, Value::from_i32(index as i32)) else {
            continue;
        };
        if is_callable(vm, resolve) {
            let _ = vm.call_value(resolve, Value::UNDEFINED, &[ctor], host);
        }
    }
    let _ = set_prop_named(vm, host, map, name, Value::UNDEFINED);
}

fn when_defined_executor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<Value> {
    let registry = global_value(vm, "customElements").as_object()?;
    let executor = get_hidden(vm, host, registry, "__ks_when_defined_executor").ok()?;
    is_callable(vm, executor).then_some(executor)
}

fn custom_elements_when_defined_executor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(name) = PENDING_WHEN_DEFINED_TAG.with(|cell| cell.borrow_mut().pop()) else {
        return Ok(Value::UNDEFINED);
    };
    let resolve = arg(args, 0);
    let Some(map_id) = when_defined_map(vm, host) else {
        return Ok(Value::UNDEFINED);
    };
    let map = Value::from_object(map_id);
    let existing = get_prop_named(vm, host, map, &name)?;
    let list = if existing.is_object() {
        existing
    } else {
        let array = make_js_array(vm, host, &[], None);
        set_prop_named(vm, host, map, &name, array)?;
        array
    };
    let len = array_len(vm, host, list);
    set_element(vm, host, list, Value::from_i32(len as i32), resolve, false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn custom_elements_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    if !is_valid_custom_element_name(&name) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "The provided name is not a valid custom element name.",
        ));
    }
    let ctor = arg(args, 1);
    if !is_callable(vm, ctor) {
        return Err(type_error("parameter 2 is not of type 'Function'"));
    }
    let prototype = get_prop_named(vm, host, ctor, "prototype")?;
    let root = with_state(|s| s.page.document_root());
    let nodes = with_state(|s| s.page.get_elements_by_tag_name(root, &name));
    with_state_mut(|s| {
        s.custom_elements.insert(name.clone(), ctor);
    });
    if prototype.is_object() {
        for node in nodes {
            upgrade_element_with_ctor(vm, host, node, ctor, prototype, true);
        }
    }
    resolve_when_defined(vm, host, &name, ctor);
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
    if !is_valid_custom_element_name(&name) {
        let error = make_dom_exception(
            vm,
            host,
            "SyntaxError",
            "The provided name is not a valid custom element name.",
        )?;
        return promise_reject(vm, host, error);
    }
    if let Some(ctor) = with_state(|s| s.custom_elements.get(&name).copied()) {
        return promise_resolve(vm, host, ctor);
    }
    let promise_ctor = global_value(vm, "Promise");
    if !is_callable(vm, promise_ctor) {
        return promise_resolve(vm, host, Value::UNDEFINED);
    }
    let Some(executor) = when_defined_executor(vm, host) else {
        return promise_resolve(vm, host, Value::UNDEFINED);
    };
    PENDING_WHEN_DEFINED_TAG.with(|cell| cell.borrow_mut().push(name.clone()));
    let result = vm.construct_value_with_target(host, promise_ctor, &[executor], promise_ctor);
    PENDING_WHEN_DEFINED_TAG.with(|cell| {
        let mut stack = cell.borrow_mut();
        if stack.last().map(String::as_str) == Some(name.as_str()) {
            stack.pop();
        }
    });
    result
}

pub(super) fn custom_elements_upgrade(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = unwrap_node_arg(vm, arg(args, 0))?;
    let candidates = with_state(|s| {
        let mut nodes = Vec::new();
        if s.page.node_type(root) == 1 {
            nodes.push(root);
        }
        nodes.extend(s.page.get_elements_by_tag_name(root, "*"));
        nodes
    });
    for node in candidates {
        let tag = with_state(|s| s.page.local_name(node).map(|name| name.to_string()));
        if let Some(tag) = tag {
            maybe_upgrade_custom_element(vm, host, node, &tag);
        }
    }
    Ok(Value::UNDEFINED)
}

fn custom_elements_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "CustomElementRegistry")?;
    Ok(Value::from_object(new_object_with_proto(vm, proto)))
}

pub(super) fn install_custom_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let registry_proto = make_proto(vm, None);
    install_perf_method(
        vm,
        host,
        registry_proto,
        "define",
        2,
        custom_elements_define,
    );
    install_perf_method(vm, host, registry_proto, "get", 1, custom_elements_get);
    install_perf_method(
        vm,
        host,
        registry_proto,
        "getName",
        1,
        custom_elements_get_name,
    );
    install_perf_method(
        vm,
        host,
        registry_proto,
        "whenDefined",
        1,
        custom_elements_when_defined,
    );
    install_perf_method(
        vm,
        host,
        registry_proto,
        "upgrade",
        1,
        custom_elements_upgrade,
    );
    let ctor = install_ctor(
        vm,
        host,
        "CustomElementRegistry",
        registry_proto,
        custom_elements_ctor,
    );
    define_function_meta(
        vm,
        host,
        Value::from_object(ctor),
        "CustomElementRegistry",
        0,
    );
    let registry_obj = new_object_with_proto(vm, Some(registry_proto));
    let map = new_object_with_proto(vm, None);
    define_hidden(
        vm,
        host,
        registry_obj,
        "__ks_when_defined",
        Value::from_object(map),
    );
    let executor_atom = vm.intern("whenDefinedExecutor");
    let executor = vm.register_native(executor_atom, custom_elements_when_defined_executor);
    define_hidden(
        vm,
        host,
        registry_obj,
        "__ks_when_defined_executor",
        executor,
    );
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
    install_element_internals(vm, host);
}

// ElementInternals

const INTERNALS_VALIDITY_FLAGS: [&str; 10] = [
    "valueMissing",
    "typeMismatch",
    "patternMismatch",
    "tooLong",
    "tooShort",
    "rangeUnderflow",
    "rangeOverflow",
    "stepMismatch",
    "badInput",
    "customError",
];

struct InternalsAriaSpec {
    attr: &'static str,
    keywords: &'static [&'static str],
    invalid: Option<&'static str>,
    default: Option<&'static str>,
}

const INTERNALS_ARIA: [(&str, InternalsAriaSpec); 8] = [
    (
        "role",
        InternalsAriaSpec {
            attr: "role",
            keywords: &[],
            invalid: None,
            default: None,
        },
    ),
    (
        "ariaLabel",
        InternalsAriaSpec {
            attr: "aria-label",
            keywords: &[],
            invalid: None,
            default: None,
        },
    ),
    (
        "ariaHidden",
        InternalsAriaSpec {
            attr: "aria-hidden",
            keywords: &["true", "false"],
            invalid: Some("false"),
            default: Some("false"),
        },
    ),
    (
        "ariaDisabled",
        InternalsAriaSpec {
            attr: "aria-disabled",
            keywords: &["true", "false"],
            invalid: Some("false"),
            default: Some("false"),
        },
    ),
    (
        "ariaChecked",
        InternalsAriaSpec {
            attr: "aria-checked",
            keywords: &["true", "false", "mixed"],
            invalid: None,
            default: None,
        },
    ),
    (
        "ariaExpanded",
        InternalsAriaSpec {
            attr: "aria-expanded",
            keywords: &["true", "false"],
            invalid: None,
            default: None,
        },
    ),
    (
        "ariaSelected",
        InternalsAriaSpec {
            attr: "aria-selected",
            keywords: &["true", "false"],
            invalid: None,
            default: None,
        },
    ),
    (
        "ariaPressed",
        InternalsAriaSpec {
            attr: "aria-pressed",
            keywords: &["true", "false", "mixed"],
            invalid: None,
            default: None,
        },
    ),
];

fn internals_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<ObjectId, JsError> {
    let obj = this_obj(this)?;
    let marker = get_hidden(vm, host, obj, "__ks_internals")?;
    if marker.as_bool() != Some(true) {
        return Err(type_error("Illegal invocation"));
    }
    Ok(obj)
}

fn internals_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, wave_dom::NodeId), JsError> {
    let obj = internals_object(vm, host, this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_internals_node")?;
    Ok((obj, node))
}

fn internals_is_form_associated(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: wave_dom::NodeId,
) -> bool {
    let Some(tag) = with_state(|s| s.page.local_name(node).map(|name| name.to_string())) else {
        return false;
    };
    if !tag.contains('-') {
        return false;
    }
    let Some(ctor) = with_state(|s| s.custom_elements.get(&tag).copied()) else {
        return false;
    };
    let Ok(prototype) = get_prop_named(vm, host, ctor, "prototype") else {
        return false;
    };
    let Some(proto_id) = prototype.as_object() else {
        return false;
    };
    let matches = with_state(|s| s.reflectors.get(node))
        .is_some_and(|el| vm.heap.header(el).proto == Some(proto_id));
    if !matches {
        return false;
    }
    get_prop_named(vm, host, ctor, "formAssociated")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false)
}

fn require_form_internals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, wave_dom::NodeId), JsError> {
    let (obj, node) = internals_target(vm, host, this)?;
    if !internals_is_form_associated(vm, host, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "ElementInternals: the element's class is not form-associated",
        ));
    }
    Ok((obj, node))
}

fn internals_attr_get(page: &WavePage, node: wave_dom::NodeId, attr: &str) -> Option<String> {
    page.get_attribute(node, &markup5ever::LocalName::from(attr))
        .map(|(_, value)| value.to_owned())
}

fn internals_attr_set(node: wave_dom::NodeId, attr: &str, value: Option<&str>) {
    let local = markup5ever::LocalName::from(attr);
    let old = with_state_mut(|s| {
        let prev = s
            .page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned());
        match value {
            Some(text) => {
                s.page.set_attribute(node, local, text);
            }
            None => {
                s.page.remove_attribute(node, &local);
            }
        }
        prev
    });
    crate::dom_bindings::bump_dom_epoch();
    crate::observers::notify_attribute(node, attr, old);
}

fn find_form_by_id(page: &WavePage, node: wave_dom::NodeId, id: &str) -> Option<wave_dom::NodeId> {
    let root = page.get_root_node(node);
    page.get_elements_by_tag_name(root, "*")
        .into_iter()
        .find(|&candidate| {
            page.namespace(candidate).is_some_and(|ns| ns.is_html())
                && page
                    .local_name(candidate)
                    .is_some_and(|name| str::eq_ignore_ascii_case(name, "form"))
                && page.get_root_node(candidate) == root
                && page
                    .get_attribute(candidate, &markup5ever::LocalName::from("id"))
                    .is_some_and(|(_, value)| value == id)
        })
}

fn internals_form_owner(page: &WavePage, node: wave_dom::NodeId) -> Option<wave_dom::NodeId> {
    if let Some((_, id)) = page.get_attribute(node, &markup5ever::LocalName::from("form")) {
        return (!id.is_empty())
            .then(|| find_form_by_id(page, node, id))
            .flatten();
    }
    let mut current = page.parent_node(node);
    while let Some(parent) = current {
        if page
            .local_name(parent)
            .is_some_and(|name| str::eq_ignore_ascii_case(name, "form"))
        {
            return Some(parent);
        }
        current = page.parent_node(parent);
    }
    None
}

fn make_internals_validity(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, flags: &[bool]) -> Value {
    let proto = proto_of_global(vm, host, "ValidityState").ok().flatten();
    let obj = new_object_with_proto(vm, proto);
    let any = flags.iter().any(|on| *on);
    for (name, &on) in INTERNALS_VALIDITY_FLAGS.iter().zip(flags.iter()) {
        let value = if on { Value::TRUE } else { Value::FALSE };
        define_visible(vm, host, obj, name, value);
    }
    let valid = if any { Value::FALSE } else { Value::TRUE };
    define_visible(vm, host, obj, "valid", valid);
    Value::from_object(obj)
}

fn internals_shadow_root(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_obj, node) = internals_target(vm, host, this)?;
    let shadow = with_state(|s| s.page.doc.element(node).and_then(|el| el.shadow_root()));
    Ok(match shadow {
        Some(shadow) => with_state_mut(|s| s.wrap_node(vm, shadow)),
        None => Value::NULL,
    })
}

fn internals_states(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = internals_object(vm, host, this)?;
    let existing = get_hidden(vm, host, obj, "__ks_internals_states")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let set_ctor = global_value(vm, "Set");
    let states = if is_callable(vm, set_ctor) {
        vm.construct_value_with_target(host, set_ctor, &[], set_ctor)?
    } else {
        Value::from_object(new_object_with_proto(vm, None))
    };
    set_hidden(vm, host, obj, "__ks_internals_states", states)?;
    Ok(states)
}

fn internals_form_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, node) = require_form_internals(vm, host, this)?;
    let form = with_state(|s| internals_form_owner(&s.page, node));
    Ok(match form {
        Some(form) => with_state_mut(|s| s.wrap_node(vm, form)),
        None => Value::NULL,
    })
}

fn internals_validity_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_form_internals(vm, host, this)?;
    let existing = get_hidden(vm, host, obj, "__ks_internals_validity")?;
    if existing.is_object() {
        return Ok(existing);
    }
    let flags = vec![false; INTERNALS_VALIDITY_FLAGS.len()];
    let validity = make_internals_validity(vm, host, &flags);
    set_hidden(vm, host, obj, "__ks_internals_validity", validity)?;
    Ok(validity)
}

fn internals_validation_message_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_form_internals(vm, host, this)?;
    let message = get_hidden(vm, host, obj, "__ks_internals_message")?;
    Ok(if message.is_undefined() {
        str_value(vm, "")
    } else {
        message
    })
}

fn internals_will_validate_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    require_form_internals(vm, host, this)?;
    Ok(Value::TRUE)
}

fn internals_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_form_internals(vm, host, this)?;
    let validity = get_hidden(vm, host, obj, "__ks_internals_validity")?;
    let valid = if validity.is_object() {
        get_prop_named(vm, host, validity, "valid")
            .map(|value| to_bool(vm, value))
            .unwrap_or(true)
    } else {
        true
    };
    Ok(if valid { Value::TRUE } else { Value::FALSE })
}

fn internals_set_form_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_form_internals(vm, host, this)?;
    let value = arg(args, 0);
    set_hidden(vm, host, obj, "__ks_internals_form_value", value)?;
    Ok(Value::UNDEFINED)
}

fn internals_set_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_form_internals(vm, host, this)?;
    let flags_arg = arg(args, 0);
    let mut flags = vec![false; INTERNALS_VALIDITY_FLAGS.len()];
    if flags_arg.is_object() {
        for (index, name) in INTERNALS_VALIDITY_FLAGS.iter().enumerate() {
            let value = get_prop_named(vm, host, flags_arg, name)?;
            flags[index] = to_bool(vm, value);
        }
    }
    let message_arg = arg(args, 1);
    let message = if message_arg.is_undefined() || message_arg.is_null() {
        String::new()
    } else {
        value_to_string(vm, host, message_arg)?
    };
    let any = flags.iter().any(|on| *on);
    if any && message.is_empty() {
        return Err(type_error("a flag needs a message"));
    }
    let validity = make_internals_validity(vm, host, &flags);
    set_hidden(vm, host, obj, "__ks_internals_validity", validity)?;
    let stored = if any { message } else { String::new() };
    let message_value = str_value(vm, &stored);
    set_hidden(vm, host, obj, "__ks_internals_message", message_value)?;
    Ok(Value::UNDEFINED)
}

fn internals_aria_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let (obj, node) = internals_target(vm, host, this)?;
    let spec = &INTERNALS_ARIA[magic as usize].1;
    let raw = with_state(|s| internals_attr_get(&s.page, node, spec.attr));
    if spec.keywords.is_empty() {
        return Ok(match raw {
            Some(text) => str_value(vm, &text),
            None => Value::NULL,
        });
    }
    if let Some(text) = raw {
        let lower = text.to_ascii_lowercase();
        let matched = spec
            .keywords
            .iter()
            .find(|keyword| **keyword == lower.as_str())
            .copied();
        if let Some(keyword) = matched {
            return Ok(str_value(vm, keyword));
        }
        return Ok(match spec.invalid {
            Some(value) => str_value(vm, value),
            None => Value::NULL,
        });
    }
    let attr = spec.attr;
    let key = format!("__ks_inter_aria_removed_{attr}");
    let removed = get_hidden(vm, host, obj, &key)?;
    if removed.as_bool() == Some(true) {
        return Ok(Value::NULL);
    }
    Ok(match spec.default {
        Some(value) => str_value(vm, value),
        None => Value::NULL,
    })
}

fn internals_aria_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let (obj, node) = internals_target(vm, host, this)?;
    let spec = &INTERNALS_ARIA[magic as usize].1;
    let value = arg(args, 0);
    let attr = spec.attr;
    let removed_key = format!("__ks_inter_aria_removed_{attr}");
    if value.is_nullish() {
        internals_attr_set(node, spec.attr, None);
        if !spec.keywords.is_empty() {
            set_hidden(vm, host, obj, &removed_key, Value::TRUE)?;
        }
    } else {
        let text = value_to_string(vm, host, value)?;
        internals_attr_set(node, spec.attr, Some(&text));
        if !spec.keywords.is_empty() {
            set_hidden(vm, host, obj, &removed_key, Value::UNDEFINED)?;
        }
    }
    Ok(Value::UNDEFINED)
}

fn install_getter_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
) {
    let atom = vm.intern(name);
    let getter = vm.register_native(atom, func);
    let getter_name = format!("get {name}");
    define_function_meta(vm, host, getter, &getter_name, 0);
    install_getter(vm, host, target, name, getter);
}

fn install_aria_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    magic: u16,
) {
    let atom = vm.intern(name);
    let get = vm.register_magic_native(atom, internals_aria_get, magic);
    let set = vm.register_magic_native(atom, internals_aria_set, magic);
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(get),
        set: Some(set),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(target), key, &desc);
}

fn install_element_internals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    let ctor = install_ctor(vm, host, "ElementInternals", proto, illegal_constructor);
    define_function_meta(vm, host, Value::from_object(ctor), "ElementInternals", 0);
    install_getter_fn(vm, host, proto, "shadowRoot", internals_shadow_root);
    install_getter_fn(vm, host, proto, "form", internals_form_get);
    install_getter_fn(vm, host, proto, "states", internals_states);
    install_getter_fn(vm, host, proto, "validity", internals_validity_get);
    install_getter_fn(
        vm,
        host,
        proto,
        "validationMessage",
        internals_validation_message_get,
    );
    install_getter_fn(vm, host, proto, "willValidate", internals_will_validate_get);
    install_perf_method(
        vm,
        host,
        proto,
        "checkValidity",
        0,
        internals_check_validity,
    );
    install_perf_method(
        vm,
        host,
        proto,
        "reportValidity",
        0,
        internals_check_validity,
    );
    install_perf_method(vm, host, proto, "setFormValue", 1, internals_set_form_value);
    install_perf_method(vm, host, proto, "setValidity", 0, internals_set_validity);
    for (index, entry) in INTERNALS_ARIA.iter().enumerate() {
        install_aria_accessor(vm, host, proto, entry.0, index as u16);
    }
}
