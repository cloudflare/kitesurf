// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `performance`, `crypto`, `console` and `customElements` bindings.

use rustc_hash::FxHashMap;
use wind::error::{ErrorKind, JsError};
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, get_element, get_property, is_callable, set_element,
    set_property,
};

use crate::state::{
    install_ctor, install_data, install_method, make_js_array, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::dom_exception::throw_dom_exception;
use super::encoding::structured_clone_inner;
use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, get_hidden, get_prop_named,
    get_prop_str, global_object_id, global_value, illegal_constructor, json_stringify,
    new_object_with_proto, opt_string, proto_of_global, promise_resolve, set_hidden, str_value,
    this_obj, to_bool, value_to_number, value_to_string,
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
    let detail_atom = vm.intern("detail");
    let detail_getter = vm.register_native(detail_atom, performance_detail_get);
    define_function_meta(vm, host, detail_getter, "get detail", 0);
    install_getter(vm, host, mark_proto, "detail", detail_getter);
    install_getter(vm, host, measure_proto, "detail", detail_getter);

    let proto = make_proto(vm, None);
    let perf_ctor = install_ctor(vm, host, "Performance", proto, illegal_constructor);
    define_function_meta(vm, host, Value::from_object(perf_ctor), "Performance", 0);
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
