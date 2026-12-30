// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `Date` constructor, statics, and full prototype surface.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use super::date_math as dm;
use super::meta::{self, MethodSpec};
use super::{
    Host, R, alloc_proto, arg, ctor, err, fresh_object, method, sval, set_prop, to_num, to_str,
    with_roots,
};
use crate::atom::Atom;
use crate::builtins::number::is_construct_call;
use crate::builtins::object::{define_data, is_callable, set_function_meta};
use crate::builtins::symbol::SYMBOL_TO_PRIMITIVE;
#[cfg(feature = "temporal")]
use crate::builtins::temporal::instant::create_instant_value;
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::platform::math;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{Vm, get_property};

pub(crate) mod cache;
pub(crate) mod parse;

const NOT_DATE: &str = "this is not a Date object.";
const NOT_PRIMITIVE: &str = "cannot convert object to primitive value";
const TO_PRIMITIVE_NAME: &str = "[Symbol.toPrimitive]";

/// Allocates an empty `Date` instance with clipped millisecond bits `time_bits`.
/// Roots `proto` under `gc_zeal` and pops directly from `free_heads[0]` otherwise.
#[inline(always)]
pub(crate) fn alloc_date_object(vm: &mut Vm, proto: ObjectId, time_bits: u64) -> ObjectId {
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap.alloc_date_fast(proto, time_bits)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = crate::heap::ObjHeader::new(ObjectKind::Date);
        header.proto = Some(proto);
        header.payload = time_bits;
        vm.rooted_alloc_object(SlabClass::Class0, header)
    }
}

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

fn hint_value(vm: &mut Vm, hint: &str) -> Value {
    if (2..=7).contains(&hint.len()) && hint.is_ascii() {
        let id = vm.heap.strings.intern_short_ascii(hint.as_bytes());
        return Value::from_string(id);
    }
    sval(vm, hint)
}

fn to_primitive_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    hint: Option<&str>,
    hint_string: bool,
) -> R<Value> {
    if !value.is_object() {
        return Ok(value);
    }
    if let Some(hint) = hint {
        let exotic = get_property(vm, host, value, Atom::from_symbol(SYMBOL_TO_PRIMITIVE))?;
        if !exotic.is_nullish() {
            if !is_callable(vm, exotic) {
                return Err(err(
                    ErrorKind::TypeError,
                    &format!(
                        "{} is not a function",
                        crate::builtins::describe::call_site_text(vm, exotic)
                    ),
                ));
            }
            let hint = hint_value(vm, hint);
            let result = vm.call_value(exotic, value, &[hint], host)?;
            if result.is_object() {
                return Err(err(ErrorKind::TypeError, NOT_PRIMITIVE));
            }
            return Ok(result);
        }
    }
    let order = if hint_string {
        [Atom::TO_STRING, Atom::VALUE_OF]
    } else {
        [Atom::VALUE_OF, Atom::TO_STRING]
    };
    for atom in order {
        let method = get_property(vm, host, value, atom)?;
        if is_callable(vm, method) {
            if let Some(id) = value.as_object()
                && vm.heap.kind_of(id) == ObjectKind::Date
                && crate::builtins::number::is_construct_call(vm, method, get_time_native)
            {
                return Ok(Value::from_number(f64::from_bits(
                    vm.heap.header(id).payload,
                )));
            }
            let result = vm.call_value(method, value, &[], host)?;
            if !result.is_object() {
                return Ok(result);
            }
        }
    }
    Err(err(ErrorKind::TypeError, NOT_PRIMITIVE))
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
    let hint_string = match vm.heap.strings.text(hint_id) {
        Some(text) => match hint_from_text(text) {
            Some(value) => value,
            None => return Err(err(ErrorKind::TypeError, "invalid hint")),
        },
        None => match vm.heap.strings.name_text(hint_id).as_str() {
            "number" => false,
            "string" | "default" => true,
            _ => return Err(err(ErrorKind::TypeError, "invalid hint")),
        },
    };
    to_primitive_impl(vm, host, this, None, hint_string)
}

fn hint_from_text(text: crate::string::Text<'_>) -> Option<bool> {
    use crate::string::Text;
    if text.eq_text(Text::Latin1(b"number")) {
        Some(false)
    } else if text.eq_text(Text::Latin1(b"string")) || text.eq_text(Text::Latin1(b"default")) {
        Some(true)
    } else {
        None
    }
}

fn base_time(host: &dyn HostHooks<Vm>, t: f64, local: bool) -> f64 {
    if !local || !t.is_finite() {
        return if local { f64::NAN } else { t };
    }
    t + f64::from(host.local_tz_offset_ms(t))
}

fn unbase_time(host: &dyn HostHooks<Vm>, base: f64, local: bool) -> f64 {
    if !local || !base.is_finite() {
        return if local { f64::NAN } else { base };
    }
    let guess = base - f64::from(host.local_tz_offset_ms(base));
    base - f64::from(host.local_tz_offset_ms(guess))
}

#[cfg(feature = "local-date-parse")]
fn parse_with_host(host: &dyn HostHooks<Vm>, text: &str) -> f64 {
    let initial = host.local_tz_offset_ms(0.0);
    let first = dm::parse_date_with_offset(text, initial);
    if !first.is_finite() {
        return first;
    }
    let actual = host.local_tz_offset_ms(first);
    if actual == initial {
        return first;
    }
    let second = dm::parse_date_with_offset(text, actual);
    if second.is_finite() { second } else { first }
}

/// Parses a heap string directly when it is flat ASCII, avoiding a `String` copy.
/// Non-ASCII and composite strings fall back to lossy UTF-8 conversion.
fn parse_string_id(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: StringId) -> R<f64> {
    if let Some(bits) = vm.date_cache.get_parsed(id, vm.heap.gc_count() as u32) {
        return Ok(f64::from_bits(bits));
    }
    let parsed = {
        #[cfg(feature = "local-date-parse")]
        {
            if let Some(text) = vm.heap.strings.fast_ascii_str(id) {
                parse_with_host(host, text)
            } else {
                let text = vm.heap.strings.try_to_rust_string_lossy(id)?;
                parse_with_host(host, &text)
            }
        }
        #[cfg(not(feature = "local-date-parse"))]
        {
            let call_args = [Value::from_string(id)];
            let result = host
                .host_call_builtin(vm, "Date", "parse", Value::UNDEFINED, &call_args)
                .unwrap_or_else(|| Err(err(ErrorKind::TypeError, "Date.parse requires a host")))?;
            result.as_f64().unwrap_or(f64::NAN)
        }
    };
    let clipped = dm::time_clip(parsed);
    vm.date_cache
        .store_parsed(id, vm.heap.gc_count() as u32, clipped.to_bits());
    Ok(clipped)
}

#[derive(Clone, Copy)]
enum Shown {
    Date,
    Time,
    Both,
}

/// The text of a time in the time zone of the user.
#[optimize(size)]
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

fn adjust_year(year: f64) -> f64 {
    let int = math::trunc(year);
    if (0.0..=99.0).contains(&int) {
        1900.0 + int
    } else {
        year
    }
}

fn number_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(number) = value.as_f64() {
        return Ok(number);
    }
    to_num(vm, host, value)
}

fn component_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], utc: bool) -> R<f64> {
    let year = adjust_year(number_arg(vm, host, arg(args, 0))?);
    let month = optional_num(vm, host, args, 1)?.unwrap_or(0.0);
    let date = optional_num(vm, host, args, 2)?.unwrap_or(1.0);
    let hours = optional_num(vm, host, args, 3)?.unwrap_or(0.0);
    let minutes = optional_num(vm, host, args, 4)?.unwrap_or(0.0);
    let seconds = optional_num(vm, host, args, 5)?.unwrap_or(0.0);
    let millis = optional_num(vm, host, args, 6)?.unwrap_or(0.0);
    let day = dm::make_day(year, month, date);
    let time = dm::make_time(hours, minutes, seconds, millis);
    Ok(unbase_time(host, dm::make_date(day, time), !utc))
}

#[inline(never)]
pub(crate) fn construct_date_fields_fast(
    vm: &mut Vm,
    host: &dyn HostHooks<Vm>,
    date_proto: ObjectId,
    slot: usize,
    argc: u8,
) -> bool {
    let n = usize::from(argc.min(7));
    if n < 2 {
        return false;
    }
    let clipped = {
        let Some(args) = vm.regs.get(slot + 1..slot + 1 + n) else {
            return false;
        };
        if args.iter().all(|v| v.is_i32()) {
            let y0 = i64::from(args[0].as_i32_unchecked());
            let year = if (0..=99).contains(&y0) {
                1900 + y0
            } else {
                y0
            };
            let month = i64::from(args[1].as_i32_unchecked());
            let date = args
                .get(2)
                .map_or(1i64, |v| i64::from(v.as_i32_unchecked()));
            let hours = args
                .get(3)
                .map_or(0i64, |v| i64::from(v.as_i32_unchecked()));
            let minutes = args
                .get(4)
                .map_or(0i64, |v| i64::from(v.as_i32_unchecked()));
            let seconds = args
                .get(5)
                .map_or(0i64, |v| i64::from(v.as_i32_unchecked()));
            let millis = args
                .get(6)
                .map_or(0i64, |v| i64::from(v.as_i32_unchecked()));
            let day = dm::make_day_i64(year, month, date);
            let local_ms = i128::from(day) * 86_400_000
                + i128::from(hours) * 3_600_000
                + i128::from(minutes) * 60_000
                + i128::from(seconds) * 1_000
                + i128::from(millis);
            const MAX_LOCAL_MS: i128 = 8_640_000_000_000_000 + i32::MAX as i128;
            if local_ms.abs() <= MAX_LOCAL_MS {
                dm::time_clip(unbase_time(host, local_ms as f64, true))
            } else {
                f64::NAN
            }
        } else if args.iter().all(|v| v.is_number() || v.is_undefined()) {
            if args
                .iter()
                .any(|v| v.is_undefined() || !v.as_number_unchecked().is_finite())
            {
                f64::NAN
            } else {
                let year = adjust_year(args[0].as_number_unchecked());
                let month = args[1].as_number_unchecked();
                let date = args.get(2).map_or(1.0, |v| v.as_number_unchecked());
                let hours = args.get(3).map_or(0.0, |v| v.as_number_unchecked());
                let minutes = args.get(4).map_or(0.0, |v| v.as_number_unchecked());
                let seconds = args.get(5).map_or(0.0, |v| v.as_number_unchecked());
                let millis = args.get(6).map_or(0.0, |v| v.as_number_unchecked());
                dm::time_clip(unbase_time(
                    host,
                    dm::make_date(
                        dm::make_day(year, month, date),
                        dm::make_time(hours, minutes, seconds, millis),
                    ),
                    true,
                ))
            }
        } else {
            return false;
        }
    };
    let id = alloc_date_object(vm, date_proto, clipped.to_bits());
    vm.regs[slot] = Value::from_object(id);
    true
}

fn single_arg_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(id) = value.as_string() {
        return parse_string_id(vm, host, id);
    }
    if let Some(id) = value.as_object() {
        if vm.heap.kind_of(id) == ObjectKind::Date {
            return Ok(f64::from_bits(vm.heap.header(id).payload));
        }
        if let Some(time) = crate::vm::host_date_time(vm, host, value) {
            return Ok(time);
        }
    }
    let primitive = to_primitive_impl(vm, host, value, Some("default"), false)?;
    if let Some(number) = primitive.as_f64() {
        return Ok(number);
    }
    if let Some(id) = primitive.as_string() {
        return parse_string_id(vm, host, id);
    }
    to_num(vm, host, primitive)
}

fn date_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if !is_construct_call(vm, this, date_ctor) {
        let now = dm::time_clip(host.now_ms());
        return Ok(sval(vm, &format_local(host, now, Shown::Both)));
    }
    let time = match args {
        [] => host.now_ms(),
        [value] => match value.as_f64() {
            Some(number) => number,
            None => single_arg_time(vm, host, *value)?,
        },
        _ => component_time(vm, host, args, false)?,
    };
    if this.as_object() == vm.intrinsics.date_ctor
        && let Some(date_proto) = vm.intrinsics.date_proto
    {
        let id = alloc_date_object(vm, date_proto, dm::time_clip(time).to_bits());
        return Ok(Value::from_object(id));
    }
    let proto = match this
        .as_object()
        .and_then(|id| crate::vm::fast_prototype(vm, id, Atom::PROTOTYPE))
    {
        Some(proto) => proto,
        None => get_property(vm, host, this, Atom::PROTOTYPE)?.as_object(),
    };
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
    let id = to_str(vm, host, arg(args, 0))?;
    Ok(Value::from_number(parse_string_id(vm, host, id)?))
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

/// The time parts in `make_time` order, so a setter's index is its offset within a day.
const TIME_EXTRACT: [fn(f64) -> f64; 4] = [
    dm::hour_from_time,
    dm::min_from_time,
    dm::sec_from_time,
    dm::ms_from_time,
];

const FIELD_MASK: u16 = 0b111;
const UTC_BIT: u16 = 1 << 3;
const YEAR_1900_BIT: u16 = 1 << 4;

const GETTER_FIELDS: [fn(f64) -> f64; 8] = [
    dm::year_from_time,
    dm::month_from_time,
    dm::date_from_time,
    dm::week_day,
    dm::hour_from_time,
    dm::min_from_time,
    dm::sec_from_time,
    dm::ms_from_time,
];

fn date_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> R<Value> {
    let extract = GETTER_FIELDS[(magic & FIELD_MASK) as usize];
    let utc = (magic & UTC_BIT) != 0;
    let t = get_time_value(vm, this)?;
    let value = extract(base_time(host, t, !utc));
    let value = if (magic & YEAR_1900_BIT) != 0 {
        value - 1900.0
    } else {
        value
    };
    Ok(Value::from_number(value))
}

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
    let minutes = if offset == 0 {
        0.0
    } else {
        -f64::from(offset) / dm::MS_PER_MINUTE
    };
    Ok(Value::from_number(minutes))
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

fn optional_num(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<Option<f64>> {
    let value = args.get(index).copied();
    value.map(|value| number_arg(vm, host, value)).transpose()
}

#[derive(Clone, Copy)]
enum SetField {
    Time(usize),
    Date,
    Month,
    FullYear,
    Year,
}

fn set_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    local: bool,
    field: SetField,
) -> R<Value> {
    let id = require_date(vm, this)?;
    let t = get_time_value(vm, this)?;
    let first = to_num(vm, host, arg(args, 0))?;
    if let SetField::Time(index) = field {
        let mut given = [None; 4];
        given[index] = Some(first);
        for (offset, slot) in given.iter_mut().enumerate().skip(index + 1) {
            *slot = optional_num(vm, host, args, offset - index)?;
        }
        if !t.is_finite() {
            return Ok(Value::from_number(f64::NAN));
        }
        let base = base_time(host, t, local);
        let mut fields = [0.0; 4];
        for (index, slot) in fields.iter_mut().enumerate() {
            *slot = given[index].unwrap_or_else(|| TIME_EXTRACT[index](base));
        }
        let time = dm::make_time(fields[0], fields[1], fields[2], fields[3]);
        let built = unbase_time(host, dm::make_date(dm::day(base), time), local);
        return Ok(store_time(vm, id, built));
    }
    if matches!(field, SetField::Year) && first.is_nan() {
        return Ok(store_time(vm, id, f64::NAN));
    }
    let second = match field {
        SetField::Month | SetField::FullYear => optional_num(vm, host, args, 1)?,
        _ => None,
    };
    let third = match field {
        SetField::FullYear => optional_num(vm, host, args, 2)?,
        _ => None,
    };
    if !t.is_finite() && !matches!(field, SetField::FullYear | SetField::Year) {
        return Ok(Value::from_number(f64::NAN));
    }
    let base = if t.is_finite() {
        base_time(host, t, local)
    } else {
        0.0
    };
    let (year, month, date) = match field {
        SetField::Date => (dm::year_from_time(base), dm::month_from_time(base), first),
        SetField::Month => (
            dm::year_from_time(base),
            first,
            second.unwrap_or_else(|| dm::date_from_time(base)),
        ),
        SetField::FullYear => (
            first,
            second.unwrap_or_else(|| dm::month_from_time(base)),
            third.unwrap_or_else(|| dm::date_from_time(base)),
        ),
        SetField::Year => (
            adjust_year(first),
            dm::month_from_time(base),
            dm::date_from_time(base),
        ),
        SetField::Time(_) => return Ok(Value::from_number(f64::NAN)),
    };
    let day = dm::make_day(year, month, date);
    let built = dm::make_date(day, dm::time_within_day(base));
    Ok(store_time(vm, id, unbase_time(host, built, local)))
}

fn date_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let field = match magic & FIELD_MASK {
        0 => SetField::Time(0),
        1 => SetField::Time(1),
        2 => SetField::Time(2),
        3 => SetField::Time(3),
        4 => SetField::Date,
        5 => SetField::Month,
        6 => SetField::FullYear,
        _ => SetField::Year,
    };
    let local = (magic & UTC_BIT) == 0;
    set_field(vm, host, this, args, local, field)
}

#[optimize(size)]
fn to_utc_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(sval(vm, &dm::to_utc_string(t)))
}

#[optimize(size)]
fn to_iso_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(sval(vm, &dm::to_iso_string(t)?))
}

#[optimize(size)]
fn local_string(vm: &mut Vm, host: Host<'_>, this: Value, shown: Shown) -> R<Value> {
    let t = get_time_value(vm, this)?;
    Ok(sval(vm, &format_local(host, t, shown)))
}

#[optimize(size)]
fn to_date_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Date)
}

#[optimize(size)]
fn to_time_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Time)
}

#[optimize(size)]
fn to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Both)
}

#[optimize(size)]
fn to_locale_date_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Date)
}

#[optimize(size)]
fn to_locale_time_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Time)
}

#[optimize(size)]
fn to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    local_string(vm, host, this, Shown::Both)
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

#[optimize(size)]
fn to_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let primitive = match crate::vm::ops::date_time_number_fast(vm, this) {
        Some(time) => Value::from_number(time),
        None => to_primitive_impl(vm, host, this, Some("number"), false)?,
    };
    if primitive.is_number() {
        let number = primitive.as_f64().unwrap_or(f64::NAN);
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
    if let Some(id) = this.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Date
        && crate::builtins::number::is_construct_call(vm, method, to_iso_string)
    {
        let t = get_time_value(vm, this)?;
        return Ok(sval(vm, &dm::to_iso_string(t)?));
    }
    vm.call_value(method, this, &[], host)
}

#[optimize(size)]
fn install_to_primitive(vm: &mut Vm, date_proto: ObjectId) -> Option<ObjectId> {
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
    native.as_object()
}

const DATE_METHODS: &[MethodSpec] = &[
    MethodSpec::direct("getTime", get_time_native),
    MethodSpec::direct("valueOf", get_time_native),
    MethodSpec::magic("getFullYear", date_getter, 0),
    MethodSpec::magic("getUTCFullYear", date_getter, UTC_BIT),
    MethodSpec::magic("getMonth", date_getter, 1),
    MethodSpec::magic("getUTCMonth", date_getter, 1 | UTC_BIT),
    MethodSpec::magic("getDate", date_getter, 2),
    MethodSpec::magic("getUTCDate", date_getter, 2 | UTC_BIT),
    MethodSpec::magic("getDay", date_getter, 3),
    MethodSpec::magic("getUTCDay", date_getter, 3 | UTC_BIT),
    MethodSpec::magic("getHours", date_getter, 4),
    MethodSpec::magic("getUTCHours", date_getter, 4 | UTC_BIT),
    MethodSpec::magic("getMinutes", date_getter, 5),
    MethodSpec::magic("getUTCMinutes", date_getter, 5 | UTC_BIT),
    MethodSpec::magic("getSeconds", date_getter, 6),
    MethodSpec::magic("getUTCSeconds", date_getter, 6 | UTC_BIT),
    MethodSpec::magic("getMilliseconds", date_getter, 7),
    MethodSpec::magic("getUTCMilliseconds", date_getter, 7 | UTC_BIT),
    MethodSpec::direct("getTimezoneOffset", get_timezone_offset),
    MethodSpec::direct("setTime", set_time_native),
    MethodSpec::magic("setMilliseconds", date_setter, 3),
    MethodSpec::magic("setUTCMilliseconds", date_setter, 3 | UTC_BIT),
    MethodSpec::magic("setSeconds", date_setter, 2),
    MethodSpec::magic("setUTCSeconds", date_setter, 2 | UTC_BIT),
    MethodSpec::magic("setMinutes", date_setter, 1),
    MethodSpec::magic("setUTCMinutes", date_setter, 1 | UTC_BIT),
    MethodSpec::magic("setHours", date_setter, 0),
    MethodSpec::magic("setUTCHours", date_setter, UTC_BIT),
    MethodSpec::magic("setDate", date_setter, 4),
    MethodSpec::magic("setUTCDate", date_setter, 4 | UTC_BIT),
    MethodSpec::magic("setMonth", date_setter, 5),
    MethodSpec::magic("setUTCMonth", date_setter, 5 | UTC_BIT),
    MethodSpec::magic("setFullYear", date_setter, 6),
    MethodSpec::magic("setUTCFullYear", date_setter, 6 | UTC_BIT),
    MethodSpec::direct("toISOString", to_iso_string),
    MethodSpec::direct("toUTCString", to_utc_string),
    MethodSpec::direct("toDateString", to_date_string),
    MethodSpec::direct("toTimeString", to_time_string),
    MethodSpec::direct("toLocaleString", to_locale_string),
    MethodSpec::direct("toLocaleDateString", to_locale_date_string),
    MethodSpec::direct("toLocaleTimeString", to_locale_time_string),
    MethodSpec::direct("toString", to_string),
    MethodSpec::direct("toJSON", to_json),
    #[cfg(feature = "temporal")]
    MethodSpec::direct("toTemporalInstant", to_temporal_instant),
    MethodSpec::magic("getYear", date_getter, YEAR_1900_BIT),
    MethodSpec::magic("setYear", date_setter, 7),
];

/// Installs `Date` and its prototype methods into the realm.
#[optimize(size)]
pub fn install_date_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let date_proto = alloc_proto(vm, object_proto);
    let proto = Value::from_object(date_proto);
    let constructor = ctor(vm, &mut host, "Date", date_ctor, Some(date_proto));
    if let Some(id) = constructor.as_object() {
        let proto_atom = Atom::PROTOTYPE;
        let _ = define_data(vm, id, proto_atom, proto, PropertyFlags::NONE);
    }
    set_prop(vm, &mut host, proto, "constructor", constructor);
    method(vm, &mut host, constructor, "now", date_now);
    method(vm, &mut host, constructor, "parse", date_parse);
    method(vm, &mut host, constructor, "UTC", date_utc);
    meta::install_methods(vm, &mut host, proto, DATE_METHODS);
    let utc_atom = vm.atoms.intern("toUTCString");
    if let Ok(utc) = get_property(vm, &mut host, proto, utc_atom) {
        let gmt_atom = vm.atoms.intern("toGMTString");
        let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        let _ = define_data(vm, date_proto, gmt_atom, utc, flags);
    }
    let date_to_primitive = install_to_primitive(vm, date_proto);
    intrinsics.date_proto = Some(date_proto);
    intrinsics.date_ctor = constructor.as_object();
    intrinsics.date_value_of = super::object::own_entry(vm, date_proto, Atom::VALUE_OF)
        .and_then(|entry| entry.value.as_object());
    intrinsics.date_to_primitive = date_to_primitive;
    let iso_atom = vm.atoms.intern("toISOString");
    intrinsics.date_to_json = super::object::own_entry(vm, date_proto, Atom::TO_JSON)
        .and_then(|entry| entry.value.as_object());
    intrinsics.date_to_iso_string = super::object::own_entry(vm, date_proto, iso_atom)
        .and_then(|entry| entry.value.as_object());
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

    #[cfg(feature = "local-date-parse")]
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

    #[cfg(feature = "local-date-parse")]
    #[test]
    fn date_string_fast_paths_and_subclass_prototype() {
        let inputs = [
            r#"'January 1 2001 00:00:00 +0000'"#,
            r#"'Jan'.repeat(1) + 'uary 1 ' + '2001 00:00:00 +0000'"#,
            r#"'Jan 1 2001 (\u00e9) 00:00:00 +0000'"#,
            r#"({ toString() { return 'January 1 2001 00:00:00 +0000'; } })"#,
        ];
        for input in inputs {
            let source = format!(
                "[new Date({input}).getTime(), Date.parse({input})].join(',')"
            );
            assert_eq!(eval(&source), "978307200000,978307200000", "{input}");
        }

        let subclass = r#"
            (() => {
                class SubDate extends Date {}
                let reads = 0;
                const proxy = new Proxy(SubDate, {
                    get(target, key, receiver) {
                        if (key === "prototype") reads++;
                        return Reflect.get(target, key, receiver);
                    },
                });
                const date = Reflect.construct(
                    Date,
                    ["January 1 2001 00:00:00 +0000"],
                    proxy,
                );
                return [
                    date instanceof SubDate,
                    Object.getPrototypeOf(date) === SubDate.prototype,
                    date.getTime(),
                    reads,
                ].join(",");
            })()
        "#;
        assert_eq!(eval(subclass), "true,true,978307200000,1");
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

    #[test]
    fn constructor_fast_paths_keep_subclassing_and_hints() {
        assert_eq!(eval("var d = new Date(1234); [d.getTime(), new Date(d).getTime(), new Date(NaN).getTime()].join('|')"), "1234|1234|NaN");
        assert_eq!(eval("var log = []; var o = { valueOf: function () { log.push('v'); return 0; }, [Symbol.toPrimitive]: function (h) { log.push(h); return 5; } }; var d = new Date(o); [d.getTime(), log.join(',')].join('|')"), "5|default");
        assert_eq!(eval("class D extends Date {} var d = new D(7); [d instanceof D, d.getTime(), Object.getPrototypeOf(d) === D.prototype].join('|')"), "true|7|true");
        assert_eq!(eval("var d = new Date(5); var hint = 'num' + 'ber'; d[Symbol.toPrimitive](hint)"), "5");
        assert_eq!(eval_err("Date.prototype[Symbol.toPrimitive].call(new Date(0), 'Default')"), ErrorKind::TypeError);
        assert_eq!(eval("new Date(2020, 0, 1, 2, 3, 4, 5).getTime()"), "1577844184005");
    }

    #[test]
    fn date_primitive_fast_paths_keep_patched_methods() {
        assert_eq!(eval("var d = new Date(1000); [d - new Date(0), JSON.stringify({d: d})].join('|')"), "1000|{\"d\":\"1970-01-01T00:00:01.000Z\"}");
        assert_eq!(eval("var d = new Date(1000); d.valueOf = function () { return 7; }; d - 0"), "7");
    }
    /// Only a call without arguments means now.
    #[cfg(feature = "local-date-parse")]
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

    #[test]
    fn date_fields_fast_path_edge_cases_and_timezones() {
        assert_eq!(
            eval(
                r#"(() => {
                    const y = (year, month, date) => {
                        const d = new Date(year, month, date);
                        return d.getUTCFullYear() + '/' + d.getUTCMonth() + '/' + d.getUTCDate();
                    };
                    return [
                        y(2000, 1, 29), y(1900, 1, 29), y(2024, 1, 29),
                        y(-4, 1, 29), y(-100, 1, 29), y(-400, 1, 29),
                        y(0, 0, 1), y(99, 0, 1), y(-0.5, 0, 1), y(-1, 0, 1), y(100, 0, 1),
                    ].join('|');
                })()"#
            ),
            "2000/1/29|1900/2/1|2024/1/29|-4/1/29|-100/2/1|-400/1/29|\
             1900/0/1|1999/0/1|1900/0/1|-1/0/1|100/0/1"
        );
        assert_eq!(
            eval(
                r#"(() => {
                    const ok = (d, args) => d.getTime() === Date.UTC(...args);
                    const log = [];
                    const d8 = new Date(2024, 0, 1, 0, 0, 0, 0, {
                        valueOf() { log.push('extra'); return 99; }
                    });
                    return [
                        ok(new Date(2024, 0), [2024, 0]),
                        ok(new Date(2024, 1, 29), [2024, 1, 29]),
                        ok(new Date(2023, 1, 29), [2023, 2, 1]),
                        ok(new Date(2024, 5, 15, 10, 20, 30, 40), [2024, 5, 15, 10, 20, 30, 40]),
                        d8.getTime() === Date.UTC(2024, 0, 1), log.length,
                        ok(new Date(1970, -1, 1), [1969, 11, 1]),
                        ok(new Date(2024, 13, 0), [2025, 1, 0]),
                        ok(new Date(2024, 0, 0), [2023, 11, 31]),
                    ].join('|');
                })()"#
            ),
            "true|true|true|true|true|0|true|true|true"
        );
        assert_eq!(
            eval(
                r#"(() => {
                    const out = [
                        new Date(275760, 8, 13, 0, 0, 0, 0).getTime(),
                        new Date(275760, 8, 13, 0, 0, 0, 1).getTime(),
                        new Date(-271821, 3, 20, 0, 0, 0, 0).getTime(),
                        new Date(-271821, 3, 20, 0, 0, 0, -1).getTime(),
                        new Date(100000000, 0, 1).getTime(),
                        new Date(1e12, 0, 1).getTime(),
                        new Date(2024, 0, undefined).getTime(),
                        new Date(NaN, 0, 1).getTime(),
                        new Date(2024, Infinity, 1).getTime(),
                        new Date(2024, 0, -Infinity).getTime(),
                    ].map(String);
                    return out.join('|');
                })()"#
            ),
            "8640000000000000|NaN|-8640000000000000|NaN|NaN|NaN|NaN|NaN|NaN|NaN"
        );
        assert_eq!(
            eval(
                r#"(() => {
                    const log = [];
                    const o = (tag, val) => ({ valueOf() { log.push(tag); return val; } });
                    const d = new Date(
                        o('y', 2024), o('m', 0), o('d', 1), o('h', 2),
                        o('mi', 3), o('s', 4), o('ms', 5),
                    );
                    const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
                    class SubDate extends Date {}
                    const sub = new SubDate(2024, 5, 15);
                    return [
                        d.getTime() === Date.UTC(2024, 0, 1, 2, 3, 4, 5),
                        log.join(','),
                        err(() => new Date(Symbol(), 0)),
                        err(() => new Date(1n, 0)),
                        sub instanceof SubDate,
                        Object.getPrototypeOf(sub) === SubDate.prototype,
                        sub.getTime() === Date.UTC(2024, 5, 15),
                    ].join('|');
                })()"#
            ),
            "true|y,m,d,h,mi,s,ms|TypeError|TypeError|true|true|true"
        );
        for (offset, expected) in [(3_600_000, -3_600_000), (-19_800_000, 19_800_000)] {
            let mut realm = Realm::new().expect("realm");
            let mut host = ClockHost { now: 0.0, offset };
            let value = realm
                .eval_value(
                    "new Date(2024, 0, 1, 12, 0, 0).getTime() - Date.UTC(2024, 0, 1, 12, 0, 0)",
                    &mut host,
                )
                .expect("offset date");
            assert_eq!(value.as_f64(), Some(f64::from(expected)), "{offset}");
        }
        struct DstHost {
            transition: f64,
        }
        impl HostHooks<Vm> for DstHost {
            fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
                if utc_ms >= self.transition {
                    7_200_000
                } else {
                    3_600_000
                }
            }
        }
        let mut realm = Realm::new().expect("realm");
        let mut host = DstHost {
            transition: 3_600_000.0,
        };
        let first = realm
            .eval_value("new Date(1970, 0, 1, 1, 0, 0).getTime()", &mut host)
            .expect("dst first");
        assert_eq!(first.as_f64(), Some(0.0));
        let second = realm
            .eval_value("new Date(1970, 0, 1, 2, 0, 0).getTime()", &mut host)
            .expect("dst second");
        assert_eq!(second.as_f64(), Some(3_600_000.0));

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"
                    var gcDates = [];
                    var gcCustomDates = [];
                    for (var gi = 0; gi < 8; gi++) {
                        gcDates.push(new Date(2024, gi % 12, 1 + gi, gi, 0, 0, 0));
                        var c = new Date(2024, gi % 12, 1 + gi, 0, 0, 0, 0);
                        c.tag = 'k' + gi;
                        c.extra = { n: gi };
                        gcCustomDates.push(c);
                    }
                    0
                "#,
            )
            .expect("date gc setup");
        for round in 0..3 {
            engine
                .eval_script(
                    r#"
                        (() => {
                            for (let i = 0; i < 12; i++) {
                                const d = new Date(2024, i % 12, 1);
                                d.tag = 'd' + i;
                                d.extra = { n: i };
                            }
                            return 0;
                        })()
                    "#,
                )
                .expect("date churn");
            engine
                .realm_mut()
                .vm
                .collect_young(&mut crate::DefaultHost);
            engine.realm_mut().vm.heap.complete_sweep();
            assert!(
                engine.realm().vm.heap.miscounted().is_empty(),
                "young round {round}"
            );
            engine
                .realm_mut()
                .vm
                .collect_garbage(&mut crate::DefaultHost);
            engine.realm_mut().vm.heap.complete_sweep();
            assert!(
                engine.realm().vm.heap.miscounted().is_empty(),
                "full round {round}"
            );
        }
        assert_eq!(
            engine
                .eval_script(
                    r#"(() => {
                        for (let i = 0; i < 8; i++) {
                            const d = gcDates[i];
                            if (d.getTime() !== Date.UTC(2024, i % 12, 1 + i, i, 0, 0, 0)) {
                                return 'bad date ' + i;
                            }
                            const c = gcCustomDates[i];
                            if (c.getTime() !== Date.UTC(2024, i % 12, 1 + i, 0, 0, 0, 0)
                                || c.tag !== 'k' + i || c.extra.n !== i) {
                                return 'bad custom ' + i;
                            }
                        }
                        return 'ok';
                    })()"#
                )
                .expect("date gc check"),
            "ok"
        );
        engine
            .eval_script(
                r#"
                    function runDates(n) {
                        let sum = 0;
                        for (let i = 0; i < n; i++) {
                            const d = new Date(2024, i % 12, 15);
                            sum += d.getTime();
                        }
                        return sum;
                    }
                    runDates(4);
                "#,
            )
            .expect("date loop setup");
        if !cfg!(feature = "gc_zeal") {
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            assert_eq!(
                engine.eval_script("runDates(20) > 0").expect("date loop"),
                "true"
            );
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0
            );
        } else {
            assert_eq!(
                engine.eval_script("runDates(20) > 0").expect("date loop"),
                "true"
            );
        }
    }
}
