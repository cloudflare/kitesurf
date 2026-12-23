// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `Date` constructor, statics, and full prototype surface.

use super::date_math as dm;
use super::{
    R, alloc_proto, arg, ctor, err, fresh_object, method, sval, set_prop, to_num, to_text,
    with_roots,
};
use crate::atom::Atom;
use crate::builtins::object::{define_data, is_callable, set_function_meta};
use crate::builtins::symbol::SYMBOL_TO_PRIMITIVE;
#[cfg(feature = "temporal")]
use crate::builtins::temporal::instant::create_instant_value;
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_property};

const NOT_DATE: &str = "this is not a Date object.";
const TO_PRIMITIVE_NAME: &str = "[Symbol.toPrimitive]";

fn require_date(vm: &Vm, this: Value) -> R<ObjectId> {
    this.as_object()
        .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Date)
        .ok_or_else(|| err(ErrorKind::TypeError, NOT_DATE))
}

fn get_time_value(vm: &Vm, this: Value) -> R<f64> {
    let id = require_date(vm, this)?;
    Ok(f64::from_bits(vm.heap.header(id).payload))
}

fn store_time(vm: &mut Vm, id: ObjectId, time: f64) -> Value {
    let clipped = dm::time_clip(time);
    let mut header = vm.heap.header(id);
    header.payload = clipped.to_bits();
    vm.heap.set_header(id, &header);
    Value::from_number(clipped)
}

fn ordinary_to_primitive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    hint_string: bool,
) -> R<Value> {
    let order = if hint_string {
        ["toString", "valueOf"]
    } else {
        ["valueOf", "toString"]
    };
    for name in order {
        let atom = vm.atoms.intern(name);
        let method = get_property(vm, host, value, atom)?;
        if !is_callable(vm, method) {
            continue;
        }
        let result = vm.call_value(method, value, &[], host)?;
        if !result.is_object() {
            return Ok(result);
        }
    }
    Err(err(
        ErrorKind::TypeError,
        "cannot convert object to primitive value",
    ))
}

fn to_primitive(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, hint: &str) -> R<Value> {
    if !value.is_object() {
        return Ok(value);
    }
    let exotic_atom = Atom::from_symbol(SYMBOL_TO_PRIMITIVE);
    let exotic = get_property(vm, host, value, exotic_atom)?;
    if !exotic.is_undefined() && !exotic.is_null() {
        if !is_callable(vm, exotic) {
            return Err(err(
                ErrorKind::TypeError,
                &format!(
                    "{} is not a function",
                    crate::builtins::describe::call_site_text(vm, exotic)
                ),
            ));
        }
        let hint_value = sval(vm, hint);
        let result = vm.call_value(exotic, value, &[hint_value], host)?;
        if result.is_object() {
            return Err(err(
                ErrorKind::TypeError,
                "cannot convert object to primitive value",
            ));
        }
        return Ok(result);
    }
    ordinary_to_primitive(vm, host, value, hint == "string")
}

fn date_to_primitive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !this.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Date.prototype[Symbol.toPrimitive] called on non-object",
        ));
    }
    let Some(hint_id) = arg(args, 0).as_string() else {
        return Err(err(ErrorKind::TypeError, "invalid hint"));
    };
    let hint = vm.heap.strings.to_rust_string_lossy(hint_id);
    match hint.as_str() {
        "number" => ordinary_to_primitive(vm, host, this, false),
        "string" | "default" => ordinary_to_primitive(vm, host, this, true),
        _ => Err(err(ErrorKind::TypeError, "invalid hint")),
    }
}

fn local_from_utc(host: &dyn HostHooks<Vm>, t: f64) -> f64 {
    if !t.is_finite() {
        return f64::NAN;
    }
    t + f64::from(host.local_tz_offset_ms(t))
}

fn utc_from_local(host: &dyn HostHooks<Vm>, local: f64) -> f64 {
    if !local.is_finite() {
        return f64::NAN;
    }
    let guess = local - f64::from(host.local_tz_offset_ms(local));
    local - f64::from(host.local_tz_offset_ms(guess))
}

fn base_time(host: &dyn HostHooks<Vm>, t: f64, local: bool) -> f64 {
    if local { local_from_utc(host, t) } else { t }
}

fn unbase_time(host: &dyn HostHooks<Vm>, base: f64, local: bool) -> f64 {
    if local {
        utc_from_local(host, base)
    } else {
        base
    }
}

fn parse_with_host(host: &dyn HostHooks<Vm>, text: &str) -> f64 {
    let Some(parsed) = dm::parse_date_parts(text) else {
        return f64::NAN;
    };
    if parsed.has_explicit_offset() {
        return parsed.resolve(0);
    }
    let initial = host.local_tz_offset_ms(0.0);
    let first = parsed.resolve(initial);
    if !first.is_finite() {
        return first;
    }
    let actual = host.local_tz_offset_ms(first);
    if actual == initial {
        return first;
    }
    let second = parsed.resolve(actual);
    if second.is_finite() { second } else { first }
}

#[derive(Clone, Copy)]
enum Shown {
    Date,
    Time,
    Both,
}

/// The text of a time in the time zone of the user.
fn format_local(host: &dyn HostHooks<Vm>, t: f64, shown: Shown) -> String {
    if !t.is_finite() {
        return "Invalid Date".to_owned();
    }
    let offset = host.local_tz_offset_ms(t);
    let local = t + f64::from(offset);
    let date = || dm::to_date_string(local);
    let time = || dm::to_time_string(local, offset);
    match shown {
        Shown::Date => date(),
        Shown::Time => time(),
        Shown::Both => format!("{} {}", date(), time()),
    }
}

fn arg_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
    default: f64,
) -> R<f64> {
    if index < args.len() {
        to_num(vm, host, args[index])
    } else {
        Ok(default)
    }
}

fn component_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], utc: bool) -> R<f64> {
    let mut year = to_num(vm, host, arg(args, 0))?;
    let month = arg_num(vm, host, args, 1, 0.0)?;
    let date = arg_num(vm, host, args, 2, 1.0)?;
    let hours = arg_num(vm, host, args, 3, 0.0)?;
    let minutes = arg_num(vm, host, args, 4, 0.0)?;
    let seconds = arg_num(vm, host, args, 5, 0.0)?;
    let millis = arg_num(vm, host, args, 6, 0.0)?;
    if year.is_finite() {
        let int = year.trunc();
        if (0.0..=99.0).contains(&int) {
            year = 1900.0 + int;
        }
    }
    let day = dm::make_day(year, month, date);
    let time = dm::make_time(hours, minutes, seconds, millis);
    let built = dm::make_date(day, time);
    if utc {
        Ok(built)
    } else {
        Ok(utc_from_local(host, built))
    }
}

fn single_arg_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(id) = value.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Date
    {
        return Ok(f64::from_bits(vm.heap.header(id).payload));
    }
    if let Some(time) = crate::vm::host_date_time(vm, host, value) {
        return Ok(time);
    }
    let primitive = to_primitive(vm, host, value, "default")?;
    if primitive.is_string() {
        let text = to_text(vm, host, primitive)?;
        return Ok(parse_with_host(host, &text));
    }
    to_num(vm, host, primitive)
}

fn is_construct_call(vm: &Vm, this: Value) -> bool {
    let Some(id) = this.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| {
            core::ptr::fn_addr_eq(native.func, date_ctor as crate::vm::NativeFnPtr)
        })
}

fn date_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if !is_construct_call(vm, this) {
        let now = dm::time_clip(host.now_ms());
        return Ok(sval(vm, &format_local(host, now, Shown::Both)));
    }
    let time = if args.is_empty() {
        host.now_ms()
    } else if args.len() == 1 {
        single_arg_time(vm, host, args[0])?
    } else {
        component_time(vm, host, args, false)?
    };
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let proto = get_property(vm, host, this, proto_atom)?.as_object();
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Date,
            SlabClass::Class0,
            ShapeId::EMPTY,
            proto,
        );
        let mut header = vm.heap.header(id);
        header.payload = dm::time_clip(time).to_bits();
        vm.heap.set_header(id, &header);
        Ok(Value::from_object(id))
    })
}

fn date_now(_vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    Ok(Value::from_number(dm::time_clip(host.now_ms())))
}

fn date_parse(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let text = to_text(vm, host, arg(args, 0))?;
    Ok(Value::from_number(parse_with_host(host, &text)))
}

fn date_utc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let time = component_time(vm, host, args, true)?;
    Ok(Value::from_number(dm::time_clip(time)))
}

fn get_time_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::from_number(get_time_value(vm, this)?))
}

fn time_getter(
    vm: &Vm,
    host: &dyn HostHooks<Vm>,
    this: Value,
    local: bool,
    extract: fn(f64) -> f64,
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(Value::from_number(extract(base_time(host, t, local))))
}

macro_rules! date_getter {
    ($name:ident, $local:expr, $extract:path) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> R<Value> {
            time_getter(vm, host, this, $local, $extract)
        }
    };
}

date_getter!(get_full_year, true, dm::year_from_time);
date_getter!(get_utc_full_year, false, dm::year_from_time);
date_getter!(get_month, true, dm::month_from_time);
date_getter!(get_utc_month, false, dm::month_from_time);
date_getter!(get_date, true, dm::date_from_time);
date_getter!(get_utc_date, false, dm::date_from_time);
date_getter!(get_day, true, dm::week_day);
date_getter!(get_utc_day, false, dm::week_day);
date_getter!(get_hours, true, dm::hour_from_time);
date_getter!(get_utc_hours, false, dm::hour_from_time);
date_getter!(get_minutes, true, dm::min_from_time);
date_getter!(get_utc_minutes, false, dm::min_from_time);
date_getter!(get_seconds, true, dm::sec_from_time);
date_getter!(get_utc_seconds, false, dm::sec_from_time);
date_getter!(get_milliseconds, true, dm::ms_from_time);
date_getter!(get_utc_milliseconds, false, dm::ms_from_time);

fn get_timezone_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    if !t.is_finite() {
        return Ok(Value::from_number(f64::NAN));
    }
    let offset = host.local_tz_offset_ms(t);
    if offset == 0 {
        return Ok(Value::from_i32(0));
    }
    Ok(Value::from_number(-f64::from(offset) / dm::MS_PER_MINUTE))
}

fn set_time_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = require_date(vm, this)?;
    let time = to_num(vm, host, arg(args, 0))?;
    Ok(store_time(vm, id, time))
}

fn invalid_time_nan() -> Value {
    Value::from_number(f64::NAN)
}

fn optional_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<Option<f64>> {
    if index < args.len() {
        Ok(Some(to_num(vm, host, args[index])?))
    } else {
        Ok(None)
    }
}

fn set_ms_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let millis = to_num(vm, host, arg(args, 0))?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let time = dm::make_time(
        dm::hour_from_time(base),
        dm::min_from_time(base),
        dm::sec_from_time(base),
        millis,
    );
    let built = unbase_time(host, dm::make_date(dm::day(base), time), local);
    Ok(store_time(vm, id, built))
}

fn set_seconds_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let seconds = to_num(vm, host, arg(args, 0))?;
    let millis = optional_num(vm, host, args, 1)?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let millis = millis.unwrap_or_else(|| dm::ms_from_time(base));
    let time = dm::make_time(
        dm::hour_from_time(base),
        dm::min_from_time(base),
        seconds,
        millis,
    );
    let built = unbase_time(host, dm::make_date(dm::day(base), time), local);
    Ok(store_time(vm, id, built))
}

fn set_minutes_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let minutes = to_num(vm, host, arg(args, 0))?;
    let seconds = optional_num(vm, host, args, 1)?;
    let millis = optional_num(vm, host, args, 2)?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let seconds = seconds.unwrap_or_else(|| dm::sec_from_time(base));
    let millis = millis.unwrap_or_else(|| dm::ms_from_time(base));
    let time = dm::make_time(dm::hour_from_time(base), minutes, seconds, millis);
    let built = unbase_time(host, dm::make_date(dm::day(base), time), local);
    Ok(store_time(vm, id, built))
}

fn set_hours_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let hours = to_num(vm, host, arg(args, 0))?;
    let minutes = optional_num(vm, host, args, 1)?;
    let seconds = optional_num(vm, host, args, 2)?;
    let millis = optional_num(vm, host, args, 3)?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let minutes = minutes.unwrap_or_else(|| dm::min_from_time(base));
    let seconds = seconds.unwrap_or_else(|| dm::sec_from_time(base));
    let millis = millis.unwrap_or_else(|| dm::ms_from_time(base));
    let time = dm::make_time(hours, minutes, seconds, millis);
    let built = unbase_time(host, dm::make_date(dm::day(base), time), local);
    Ok(store_time(vm, id, built))
}

fn set_date_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let date = to_num(vm, host, arg(args, 0))?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let day = dm::make_day(dm::year_from_time(base), dm::month_from_time(base), date);
    let built = dm::make_date(day, dm::time_within_day(base));
    Ok(store_time(vm, id, unbase_time(host, built, local)))
}

fn set_month_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let month = to_num(vm, host, arg(args, 0))?;
    let date = optional_num(vm, host, args, 1)?;
    if !t.is_finite() {
        return Ok(invalid_time_nan());
    }
    let base = base_time(host, t, local);
    let date = date.unwrap_or_else(|| dm::date_from_time(base));
    let day = dm::make_day(dm::year_from_time(base), month, date);
    let built = dm::make_date(day, dm::time_within_day(base));
    Ok(store_time(vm, id, unbase_time(host, built, local)))
}

fn set_full_year_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let year = to_num(vm, host, arg(args, 0))?;
    let base = if t.is_finite() {
        base_time(host, t, local)
    } else {
        0.0
    };
    let month = arg_num(vm, host, args, 1, dm::month_from_time(base))?;
    let date = arg_num(vm, host, args, 2, dm::date_from_time(base))?;
    let day = dm::make_day(year, month, date);
    let built = dm::make_date(day, dm::time_within_day(base));
    Ok(store_time(vm, id, unbase_time(host, built, local)))
}

macro_rules! local_setter {
    ($name:ident, $implementation:ident, $local:expr) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> R<Value> {
            $implementation(vm, host, this, args, $local)
        }
    };
}

local_setter!(set_milliseconds, set_ms_impl, true);
local_setter!(set_utc_milliseconds, set_ms_impl, false);
local_setter!(set_seconds, set_seconds_impl, true);
local_setter!(set_utc_seconds, set_seconds_impl, false);
local_setter!(set_minutes, set_minutes_impl, true);
local_setter!(set_utc_minutes, set_minutes_impl, false);
local_setter!(set_hours, set_hours_impl, true);
local_setter!(set_utc_hours, set_hours_impl, false);
local_setter!(set_date, set_date_impl, true);
local_setter!(set_utc_date, set_date_impl, false);
local_setter!(set_month, set_month_impl, true);
local_setter!(set_utc_month, set_month_impl, false);
local_setter!(set_full_year, set_full_year_impl, true);
local_setter!(set_utc_full_year, set_full_year_impl, false);

fn get_year(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let t = get_time_value(vm, this)?;
    if !t.is_finite() {
        return Ok(Value::from_number(f64::NAN));
    }
    let local = local_from_utc(host, t);
    Ok(Value::from_number(dm::year_from_time(local) - 1900.0))
}

fn set_year(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let year = to_num(vm, host, arg(args, 0))?;
    if year.is_nan() {
        return Ok(store_time(vm, id, f64::NAN));
    }
    let base = if t.is_finite() {
        local_from_utc(host, t)
    } else {
        0.0
    };
    let adjusted = {
        let int = year.trunc();
        if (0.0..=99.0).contains(&int) {
            1900.0 + int
        } else {
            year
        }
    };
    let day = dm::make_day(
        adjusted,
        dm::month_from_time(base),
        dm::date_from_time(base),
    );
    let built = dm::make_date(day, dm::time_within_day(base));
    Ok(store_time(vm, id, utc_from_local(host, built)))
}

fn to_utc_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(sval(vm, &dm::to_utc_string(t)))
}

macro_rules! local_string {
    ($name:ident, $shown:expr) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> R<Value> {
            let t = get_time_value(vm, this)?;
            Ok(sval(vm, &format_local(host, t, $shown)))
        }
    };
}

local_string!(to_string, Shown::Both);
local_string!(to_date_string, Shown::Date);
local_string!(to_time_string, Shown::Time);
local_string!(to_locale_string, Shown::Both);
local_string!(to_locale_date_string, Shown::Date);
local_string!(to_locale_time_string, Shown::Time);

fn to_iso_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(sval(vm, &dm::to_iso_string(t)?))
}

#[cfg(feature = "temporal")]
fn to_temporal_instant(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    if !t.is_finite() {
        return Err(err(ErrorKind::RangeError, "Invalid time value"));
    }
    let ns = (t as i128) * 1_000_000;
    create_instant_value(vm, ns)
}

fn to_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let primitive = to_primitive(vm, host, this, "number")?;
    if primitive.is_number() {
        let number = if let Some(int) = primitive.as_i32() {
            f64::from(int)
        } else {
            primitive.as_f64_unchecked()
        };
        if !number.is_finite() {
            return Ok(Value::NULL);
        }
    } else if primitive.as_bigint().is_some() {
        return Err(err(
            ErrorKind::TypeError,
            "BigInt is not a valid date value",
        ));
    }
    let atom = vm.atoms.intern("toISOString");
    let method = get_property(vm, host, this, atom)?;
    vm.call_value(method, this, &[], host)
}

fn install_to_primitive(vm: &mut Vm, date_proto: ObjectId) {
    let name_atom = vm.atoms.intern(TO_PRIMITIVE_NAME);
    let native = vm.register_native(name_atom, date_to_primitive);
    if let Some(id) = native.as_object() {
        let mut header = vm.heap.header(id);
        header.flags &= !FLAG_CTOR;
        vm.heap.set_header(id, &header);
    }
    set_function_meta(vm, native, TO_PRIMITIVE_NAME, 1);
    let atom = Atom::from_symbol(SYMBOL_TO_PRIMITIVE);
    let _ = define_data(vm, date_proto, atom, native, PropertyFlags::CONFIGURABLE);
}

/// Installs `Date` and its prototype methods into the realm.
pub fn install_date_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let date_proto = alloc_proto(vm, object_proto);
    let proto = Value::from_object(date_proto);
    let constructor = ctor(vm, &mut host, "Date", date_ctor, Some(date_proto));
    if let Some(id) = constructor.as_object() {
        let proto_atom = crate::atom::Atom::PROTOTYPE;
        let _ = define_data(vm, id, proto_atom, proto, PropertyFlags::NONE);
    }
    set_prop(vm, &mut host, proto, "constructor", constructor);
    method(vm, &mut host, constructor, "now", date_now);
    method(vm, &mut host, constructor, "parse", date_parse);
    method(vm, &mut host, constructor, "UTC", date_utc);
    let methods: &[(&str, crate::vm::NativeFnPtr)] = &[
        ("getTime", get_time_native),
        ("valueOf", get_time_native),
        ("getFullYear", get_full_year),
        ("getUTCFullYear", get_utc_full_year),
        ("getMonth", get_month),
        ("getUTCMonth", get_utc_month),
        ("getDate", get_date),
        ("getUTCDate", get_utc_date),
        ("getDay", get_day),
        ("getUTCDay", get_utc_day),
        ("getHours", get_hours),
        ("getUTCHours", get_utc_hours),
        ("getMinutes", get_minutes),
        ("getUTCMinutes", get_utc_minutes),
        ("getSeconds", get_seconds),
        ("getUTCSeconds", get_utc_seconds),
        ("getMilliseconds", get_milliseconds),
        ("getUTCMilliseconds", get_utc_milliseconds),
        ("getTimezoneOffset", get_timezone_offset),
        ("setTime", set_time_native),
        ("setMilliseconds", set_milliseconds),
        ("setUTCMilliseconds", set_utc_milliseconds),
        ("setSeconds", set_seconds),
        ("setUTCSeconds", set_utc_seconds),
        ("setMinutes", set_minutes),
        ("setUTCMinutes", set_utc_minutes),
        ("setHours", set_hours),
        ("setUTCHours", set_utc_hours),
        ("setDate", set_date),
        ("setUTCDate", set_utc_date),
        ("setMonth", set_month),
        ("setUTCMonth", set_utc_month),
        ("setFullYear", set_full_year),
        ("setUTCFullYear", set_utc_full_year),
        ("toISOString", to_iso_string),
        ("toUTCString", to_utc_string),
        ("toDateString", to_date_string),
        ("toTimeString", to_time_string),
        ("toLocaleString", to_locale_string),
        ("toLocaleDateString", to_locale_date_string),
        ("toLocaleTimeString", to_locale_time_string),
        ("toString", to_string),
        ("toJSON", to_json),
        #[cfg(feature = "temporal")]
        ("toTemporalInstant", to_temporal_instant),
        ("getYear", get_year),
        ("setYear", set_year),
    ];
    for &(name, function) in methods {
        method(vm, &mut host, proto, name, function);
    }
    let utc_atom = vm.atoms.intern("toUTCString");
    if let Ok(utc) = get_property(vm, &mut host, proto, utc_atom) {
        let gmt_atom = vm.atoms.intern("toGMTString");
        let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        let _ = define_data(vm, date_proto, gmt_atom, utc, flags);
    }
    install_to_primitive(vm, date_proto);
    vm.exit_roots(base);
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::realm::Realm;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn eval_err(source: &str) -> ErrorKind {
        crate::eval_fresh(source)
            .expect_err(source)
            .kind
    }

    #[test]
    #[rustfmt::skip]
    fn symbol_to_primitive_hint_dispatch() {
        assert_eq!(eval("var d = new Date(0); var f = d[Symbol.toPrimitive]; [typeof f, f.call(d, 'number'), f.call(d, 'string').length > 0, f.call(d, 'default').length > 0].join('|')"), "function|0|true|true");
        assert_eq!(eval("var o = { toString: function() { return 's'; }, valueOf: function() { return 7; } }; var f = Date.prototype[Symbol.toPrimitive]; [f.call(o, 'string'), f.call(o, 'default'), f.call(o, 'number')].join('|')"), "s|s|7");
        assert_eq!(eval("var read = 0; var o = { get valueOf() { read += 1; }, toString: function() { return 't'; } }; Date.prototype[Symbol.toPrimitive].call(o, 'default') + ':' + read"), "t:0");
        assert_eq!(eval("var d = Object.getOwnPropertyDescriptor(Date.prototype, Symbol.toPrimitive); [d.writable, d.enumerable, d.configurable, Date.prototype[Symbol.toPrimitive].name, Date.prototype[Symbol.toPrimitive].length].join('|')"), "false|false|true|[Symbol.toPrimitive]|1");
        assert_eq!(eval_err("Date.prototype[Symbol.toPrimitive].call(undefined, 'string')"), ErrorKind::TypeError);
        assert_eq!(eval_err("Date.prototype[Symbol.toPrimitive].call(new Date(0), { toString: function () { return 'number'; } })"), ErrorKind::TypeError);
        assert_eq!(eval_err("Date.prototype[Symbol.toPrimitive].call(new Date(0), 'String')"), ErrorKind::TypeError);
        assert_eq!(eval_err("Date.prototype[Symbol.toPrimitive].call({ valueOf: null, toString: null }, 'number')"), ErrorKind::TypeError);
    }

    struct ClockHost {
        now: f64,
        offset: i32,
    }

    impl HostHooks<Vm> for ClockHost {
        fn now_ms(&self) -> f64 {
            self.now
        }

        fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 {
            self.offset
        }
    }

    #[test]
    fn constructors_and_statics_match_node() {
        assert_eq!(eval("Date.UTC(2020, 0, 1)"), "1577836800000");
        assert_eq!(eval("Date.UTC(99, 0, 1)"), "915148800000");
        assert_eq!(eval("Date.parse('1970-01-01T00:00:00.000Z')"), "0");
        assert_eq!(eval("Date.parse('2020-01-02T03:04:05.006Z')"), "1577934245006");
        assert_eq!(eval("Date.now()"), "0");
        assert_eq!(eval("Date()"), "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)");
        assert_eq!(eval("new Date(0).getTime()"), "0");
        assert_eq!(eval("new Date(2020, 0, 1).getTime()"), "1577836800000");
        assert_eq!(eval("new Date(99, 0, 1).getUTCFullYear()"), "1999");
        assert_eq!(eval("new Date(1577934245006).toISOString()"), "2020-01-02T03:04:05.006Z");
        assert_eq!(eval("new Date('2020-01-02T03:04:05.006Z').toISOString()"), "2020-01-02T03:04:05.006Z");
        assert_eq!(eval("new Date(new Date(123)).getTime()"), "123");
        assert_eq!(eval("new Date(0).toUTCString()"), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(eval("new Date(0).toGMTString()"), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(eval("new Date(0).toDateString()"), "Thu Jan 01 1970");
        assert_eq!(eval("new Date(0).toTimeString()"), "00:00:00 GMT+0000 (Coordinated Universal Time)");
        assert_eq!(eval("new Date(0).toString()"), "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)");
        assert_eq!(eval("new Date(0).toJSON()"), "1970-01-01T00:00:00.000Z");
        assert_eq!(eval("JSON.stringify(new Date(0))"), "\"1970-01-01T00:00:00.000Z\"");
        assert_eq!(eval("Date.UTC(1970)"), "0");
        assert_eq!(eval("Date.prototype.toGMTString === Date.prototype.toUTCString"), "true");
        #[cfg(feature = "temporal")]
        assert_eq!(eval("new Date(0).toTemporalInstant().epochNanoseconds"), "0");
        assert_eq!(eval("typeof Date.prototype.toLocaleString + typeof Date.prototype.toLocaleDateString + typeof Date.prototype.toLocaleTimeString"), "functionfunctionfunction");
        assert_eq!(eval("var log = []; var o = {}; o[Symbol.toPrimitive] = function (h) { log.push(h); return 5; }; new Date(o).getTime() + ':' + log.join()"), "5:default");
    }

    #[test]
    fn getters_setters_and_invalid_dates() {
        assert_eq!(eval("new Date(1577934245006).getUTCFullYear()"), "2020");
        assert_eq!(eval("new Date(1577934245006).getUTCMonth()"), "0");
        assert_eq!(eval("new Date(1577934245006).getUTCDate()"), "2");
        assert_eq!(eval("new Date(1577934245006).getUTCDay()"), "4");
        assert_eq!(eval("new Date(1577934245006).getUTCHours()"), "3");
        assert_eq!(eval("new Date(1577934245006).getUTCMinutes()"), "4");
        assert_eq!(eval("new Date(1577934245006).getUTCSeconds()"), "5");
        assert_eq!(eval("new Date(1577934245006).getUTCMilliseconds()"), "6");
        assert_eq!(eval("new Date(0).getFullYear()"), "1970");
        assert_eq!(eval("new Date(0).getMonth()"), "0");
        assert_eq!(eval("new Date(0).getDate()"), "1");
        assert_eq!(eval("new Date(0).getDay()"), "4");
        assert_eq!(eval("new Date(0).getHours()"), "0");
        assert_eq!(eval("new Date(0).getMinutes()"), "0");
        assert_eq!(eval("new Date(0).getSeconds()"), "0");
        assert_eq!(eval("new Date(0).getMilliseconds()"), "0");
        assert_eq!(eval("new Date(0).getTimezoneOffset()"), "0");
        assert_eq!(eval("new Date(0).getYear()"), "70");
        assert_eq!(eval("new Date(0).valueOf()"), "0");
        assert_eq!(eval("new Date(0).setTime(1234)"), "1234");
        assert_eq!(eval("new Date(0).setUTCMilliseconds(500)"), "500");
        assert_eq!(eval("new Date(0).setUTCSeconds(30)"), "30000");
        assert_eq!(eval("new Date(0).setUTCSeconds(30, 500)"), "30500");
        assert_eq!(eval("var d = new Date(0); d.setUTCSeconds(30); d.getUTCMilliseconds()"), "0");
        assert_eq!(eval("new Date(0).setUTCMinutes(1, 2, 3)"), "62003");
        assert_eq!(eval("new Date(0).setUTCHours(1, 2, 3, 4)"), "3723004");
        assert_eq!(eval("new Date(0).setUTCDate(15)"), "1209600000");
        assert_eq!(eval("new Date(0).setUTCMonth(1)"), "2678400000");
        assert_eq!(eval("new Date(0).setUTCMonth(1, 29)"), "5097600000");
        assert_eq!(eval("new Date(0).setUTCFullYear(2021)"), "1609459200000");
        assert_eq!(eval("new Date(0).setUTCFullYear(2021, 5, 15)"), "1623715200000");
        assert_eq!(eval("new Date(0).setMilliseconds(1)"), "1");
        assert_eq!(eval("new Date(0).setSeconds(1)"), "1000");
        assert_eq!(eval("new Date(0).setMinutes(1)"), "60000");
        assert_eq!(eval("new Date(0).setHours(1)"), "3600000");
        assert_eq!(eval("new Date(0).setDate(2)"), "86400000");
        assert_eq!(eval("new Date(0).setMonth(1)"), "2678400000");
        assert_eq!(eval("new Date(0).setFullYear(2021)"), "1609459200000");
        assert_eq!(eval("new Date(0).setYear(99)"), "915148800000");
        assert_eq!(eval("new Date(0).setYear(2021)"), "1609459200000");
        assert_eq!(eval("new Date(NaN).setUTCFullYear(2020)"), "1577836800000");
        assert_eq!(eval("var d = new Date(NaN); var r = d.setDate({ valueOf: function () { d.setTime(0); return 1; } }); [r !== r, d.getTime()].join()"), "true,0");
        assert_eq!(eval("new Date(NaN).getUTCFullYear()"), "NaN");
        assert_eq!(eval("new Date(NaN).toJSON()"), "null");
        assert_eq!(eval_err("new Date(NaN).toISOString()"), ErrorKind::RangeError);
        assert_eq!(eval_err("Date.prototype.getTime.call({})"), ErrorKind::TypeError);
        assert_eq!(eval_err("Date.prototype.toISOString.call(1)"), ErrorKind::TypeError);
    }

    #[test]
    fn host_clock_and_timezone_hooks_apply() {
        let mut realm = Realm::new().expect("realm");
        let mut host = ClockHost {
            now: 1234.9,
            offset: 3_600_000,
        };
        let now = realm.eval_value("Date.now()", &mut host).expect("now");
        assert_eq!(now.as_i32(), Some(1234));
        let value = realm
            .eval_value("new Date(0).getTimezoneOffset()", &mut host)
            .expect("offset");
        assert_eq!(value.as_i32(), Some(-60));
        let local = realm
            .eval_value("new Date(0).getHours()", &mut host)
            .expect("local hour");
        assert_eq!(local.as_i32(), Some(1));
        let string = realm
            .eval_value("new Date(0).toString()", &mut host)
            .expect("string");
        let id = string.as_string().expect("string value");
        assert!(realm.vm.heap.strings.to_rust_string_lossy(id).contains("01:00:00"));
    }

    #[test]
    fn dates_are_shown_in_the_time_zone_of_the_user() {
        let source = "const d = new Date(0); [d, d.toDateString(), d.toTimeString(), d.toUTCString()].join('|')";
        for (offset, expected) in [
            (0, "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)|Thu Jan 01 1970|00:00:00 GMT+0000 (Coordinated Universal Time)"),
            (3_600_000, "Thu Jan 01 1970 01:00:00 GMT+0100|Thu Jan 01 1970|01:00:00 GMT+0100"),
            (-19_800_000, "Wed Dec 31 1969 18:30:00 GMT-0530|Wed Dec 31 1969|18:30:00 GMT-0530"),
        ] {
            let mut realm = Realm::new().expect("realm");
            let mut host = ClockHost { now: 0.0, offset };
            let shown = realm.eval_value(source, &mut host).expect("shown");
            let shown = realm.vm.heap.strings.to_rust_string_lossy(shown.as_string().expect("text"));
            assert_eq!(shown, format!("{expected}|Thu, 01 Jan 1970 00:00:00 GMT"), "{offset}");
        }
    }

    struct DstHost;

    impl HostHooks<Vm> for DstHost {
        fn now_ms(&self) -> f64 {
            0.0
        }

        fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
            // Zero at the epoch, then an hour before 2020-07-01 and two hours after.
            if utc_ms == 0.0 {
                0
            } else if utc_ms < 1_593_561_600_000.0 {
                3_600_000
            } else {
                7_200_000
            }
        }
    }

    #[test]
    fn parse_with_host_resolves_dst_once_after_parsing() {
        let host = DstHost;
        assert_eq!(
            parse_with_host(&host, "2020-07-01T12:00:00Z"),
            1_593_604_800_000.0
        );
        assert_eq!(
            parse_with_host(&host, "2020-07-01T12:00:00+02:00"),
            1_593_597_600_000.0
        );
        assert_eq!(
            parse_with_host(&host, "2020-07-01T12:00:00"),
            1_593_597_600_000.0
        );
        assert_eq!(
            parse_with_host(&host, "Jul 1 2020 12:00:00"),
            1_593_597_600_000.0
        );
        assert_eq!(
            parse_with_host(&host, "Jul 1 2020 12:00:00 GMT"),
            1_593_604_800_000.0
        );
        assert!(parse_with_host(&host, "not a date").is_nan());
    }

    #[test]
    #[ignore]
    fn bench_double_parse_date() {
        use std::time::Instant;
        let host = DstHost;
        let iso = "2020-07-01T12:00:00";
        let legacy = "Jul 1 2020 12:00:00";
        let start = Instant::now();
        let mut sum = 0.0;
        for _ in 0..50_000 {
            sum += parse_with_host(&host, iso);
            sum += parse_with_host(&host, legacy);
        }
        println!(
            "bench_double_parse_date: 50000 ISO + 50000 legacy strings in {:.3} ms (sum {sum})",
            start.elapsed().as_secs_f64() * 1_000.0
        );
    }

    /// Only a call without arguments means now.
    #[test]
    fn a_date_from_a_missing_value_is_invalid() {
        let mut realm = Realm::new().expect("realm");
        let mut host = ClockHost { now: 5.0, offset: 0 };
        let source = "[new Date(), new Date(undefined), new Date({}.missing), new Date(null), new Date(undefined, 1), \
            new Date(new Date(undefined)), new Date('')].map((d) => d.getTime()).join()";
        let times = realm.eval_value(source, &mut host).expect("times");
        let times = realm.vm.heap.strings.to_rust_string_lossy(times.as_string().expect("text"));
        assert_eq!(times, "5,NaN,NaN,0,NaN,NaN,NaN");
    }
}
