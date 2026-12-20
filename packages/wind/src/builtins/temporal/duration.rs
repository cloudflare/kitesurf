// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Temporal.Duration` constructor, statics and prototype surface.

use super::calendar::{self as cal, DurationRec, RoundingMode, TemporalUnit};
use super::plain;
use super::{
    TAG_DATE, TAG_DATETIME, TAG_DURATION, TAG_MONTH_DAY, TAG_TIME, TAG_YEAR_MONTH, add_constructor,
    add_getter, add_method_len, allocate_instance, instance_slots, intrinsic_proto, make_instance,
    option_string, option_value,
};
use crate::atom::Atom;
use crate::builtins::object::{define_data, own_entry};
use crate::builtins::{R, arg, err, to_num};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, SymbolId, Value};
use crate::vm::{Vm, get_property};

#[rustfmt::skip]
mod imp {
use super::*;

const SLOT_SYMBOL: SymbolId = SymbolId(15);
const DURATION_FIELDS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];

fn num(value: i64) -> Value {
    Value::from_number(value as f64)
}

fn bool(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn slot_atom() -> Atom {
    Atom::from_symbol(SLOT_SYMBOL)
}

fn store_fields(vm: &mut Vm, id: ObjectId, fields: [i64; 10]) {
    let mut bytes = [0u8; 80];
    for (index, value) in fields.iter().enumerate() {
        bytes[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }
    let string = vm.heap.strings.intern_latin1(&bytes);
    let _ = define_data(
        vm,
        id,
        slot_atom(),
        Value::from_string(string),
        PropertyFlags::NONE,
    );
}

fn read_fields(vm: &mut Vm, value: Value) -> Option<DurationRec> {
    instance_slots(vm, value, TAG_DURATION)?;
    let id = value.as_object()?;
    let entry = own_entry(vm, id, slot_atom())?;
    let string = entry.value.as_string()?;
    let bytes = vm.heap.strings.as_latin1(string)?;
    if bytes.len() != 80 {
        return None;
    }
    let mut fields = [0i64; 10];
    for (index, slot) in fields.iter_mut().enumerate() {
        let chunk: [u8; 8] = bytes[index * 8..index * 8 + 8].try_into().ok()?;
        *slot = i64::from_le_bytes(chunk);
    }
    Some(DurationRec::from_array(fields))
}

fn require_duration(vm: &mut Vm, value: Value) -> R<DurationRec> {
    read_fields(vm, value).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.Duration"))
}

/// Builds a `Temporal.Duration` instance using `proto`.
pub(crate) fn make_duration(vm: &mut Vm, proto: ObjectId, duration: DurationRec) -> Value {
    let base = vm.enter_roots();
    let value = make_instance(vm, proto, TAG_DURATION, 0, 0);
    vm.root_temp(value);
    if let Some(id) = value.as_object() {
        store_fields(vm, id, duration.to_array());
    }
    vm.exit_roots(base);
    value
}

fn new_duration(vm: &mut Vm, duration: DurationRec) -> R<Value> {
    let proto = intrinsic_proto(vm, "Duration")?;
    Ok(make_duration(vm, proto, duration))
}

fn to_integer_integral(vm: &mut Vm, value: Value) -> R<i64> {
    if let Some(int) = value.as_i32() {
        return Ok(i64::from(int));
    }
    let number = to_num(vm, value)?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
        return Err(err(ErrorKind::RangeError, "duration field must be an integer"));
    }
    Ok(number as i64)
}

fn read_fields_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value) -> R<[i64; 10]> {
    let mut fields = [0i64; 10];
    for (index, name) in DURATION_FIELDS.iter().enumerate() {
        let atom = vm.atoms.intern(name);
        let value = get_property(vm, host, object, atom)?;
        if !value.is_undefined() {
            fields[index] = to_integer_integral(vm, value)?;
        }
    }
    Ok(fields)
}

/// Converts a duration-like value to a duration record.
pub(crate) fn to_temporal_duration(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<DurationRec> {
    if let Some(string) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(string);
        return cal::parse_iso_duration(&text).ok_or_else(|| {
            err(
                ErrorKind::RangeError,
                "invalid ISO 8601 duration string",
            )
        });
    }
    if value.is_object() {
        if let Some(duration) = read_fields(vm, value) {
            return Ok(duration);
        }
        let others = [
            TAG_DATE,
            TAG_TIME,
            TAG_DATETIME,
            TAG_YEAR_MONTH,
            TAG_MONTH_DAY,
        ];
        if others
            .iter()
            .any(|&tag| instance_slots(vm, value, tag).is_some())
        {
            return Err(err(
                ErrorKind::TypeError,
                "value is not a Temporal.Duration",
            ));
        }
        let fields = read_fields_object(vm, host, value)?;
        let duration = DurationRec::from_array(fields);
        if !cal::is_valid_duration(&duration) {
            return Err(err(ErrorKind::RangeError, "invalid duration"));
        }
        return Ok(duration);
    }
    Err(err(ErrorKind::TypeError, "invalid duration value"))
}

fn duration_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let mut fields = [0i64; 10];
    for (index, slot) in fields.iter_mut().enumerate() {
        if let Some(value) = args.get(index).copied()
            && !value.is_undefined()
        {
            *slot = to_integer_integral(vm, value)?;
        }
    }
    let duration = DurationRec::from_array(fields);
    if !cal::is_valid_duration(&duration) {
        return Err(err(ErrorKind::RangeError, "invalid duration"));
    }
    allocate_instance(vm, host, this, duration_ctor, "Duration", (TAG_DURATION, 0, 0))?;
    new_duration(vm, duration)
}

fn duration_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    new_duration(vm, duration)
}

fn compare_durations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    duration: DurationRec,
    other: DurationRec,
    relative_to: Option<Value>,
) -> R<i32> {
    let left = duration_epoch_ns(vm, host, duration, relative_to)?;
    let right = duration_epoch_ns(vm, host, other, relative_to)?;
    Ok(if left < right {
        -1
    } else if left > right {
        1
    } else {
        0
    })
}

fn duration_epoch_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    duration: DurationRec,
    relative_to: Option<Value>,
) -> R<i128> {
    let calendar_fields =
        duration.years != 0 || duration.months != 0 || duration.weeks != 0;
    if calendar_fields {
        let Some(relative) = relative_to else {
            return Err(err(
                ErrorKind::RangeError,
                "relativeTo is required for calendar units",
            ));
        };
        let (date, _) = plain::relative_date_time(vm, host, relative)?;
        let added = cal::add_iso_date(
            date,
            duration.years,
            duration.months,
            duration.weeks,
            duration.days,
        )
        .ok_or_else(|| err(ErrorKind::RangeError, "duration out of range"))?;
        let base_day = i128::from(cal::iso_to_epoch_days(date.year, date.month, date.day));
        let day = i128::from(cal::iso_to_epoch_days(added.year, added.month, added.day));
        return Ok((day - base_day) * i128::from(cal::NS_PER_DAY) + cal::total_time_nanos(&duration));
    }
    let days = i128::from(duration.days) + i128::from(duration.weeks) * 7;
    Ok(days * i128::from(cal::NS_PER_DAY) + cal::total_time_nanos(&duration))
}

fn parse_relative_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> R<Option<Value>> {
    let relative = option_value(vm, host, options, "relativeTo")?;
    Ok(if relative.is_undefined() {
        None
    } else {
        Some(relative)
    })
}

fn duration_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let left = to_temporal_duration(vm, host, arg(args, 0))?;
    let right = to_temporal_duration(vm, host, arg(args, 1))?;
    let relative = parse_relative_option(vm, host, arg(args, 2))?;
    let order = compare_durations(vm, host, left, right, relative)?;
    Ok(Value::from_i32(order))
}

macro_rules! duration_getter {
    ($name:ident, $field:ident) => {
        fn $name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> R<Value> {
            let duration = require_duration(vm, this)?;
            Ok(num(duration.$field))
        }
    };
}

duration_getter!(get_years, years);
duration_getter!(get_months, months);
duration_getter!(get_weeks, weeks);
duration_getter!(get_days, days);
duration_getter!(get_hours, hours);
duration_getter!(get_minutes, minutes);
duration_getter!(get_seconds, seconds);
duration_getter!(get_milliseconds, milliseconds);
duration_getter!(get_microseconds, microseconds);
duration_getter!(get_nanoseconds, nanoseconds);

fn get_sign(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    Ok(Value::from_i32(cal::duration_sign(&duration)))
}

fn get_blank(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    Ok(bool(cal::duration_sign(&duration) == 0))
}

fn negated(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    new_duration(vm, cal::negate_duration(&duration))
}

fn abs(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    let result = if cal::duration_sign(&duration) < 0 {
        cal::negate_duration(&duration)
    } else {
        duration
    };
    new_duration(vm, result)
}

fn duration_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    let fields_value = arg(args, 0);
    if !fields_value.is_object() {
        return Err(err(ErrorKind::TypeError, "fields must be an object"));
    }
    let mut fields = duration.to_array();
    for (index, name) in DURATION_FIELDS.iter().enumerate() {
        let atom = vm.atoms.intern(name);
        let value = get_property(vm, host, fields_value, atom)?;
        if !value.is_undefined() {
            fields[index] = to_integer_integral(vm, value)?;
        }
    }
    let result = DurationRec::from_array(fields);
    if !cal::is_valid_duration(&result) {
        return Err(err(ErrorKind::RangeError, "invalid duration"));
    }
    new_duration(vm, result)
}

fn fit_i64(value: i128) -> R<i64> {
    i64::try_from(value).map_err(|_| err(ErrorKind::RangeError, "duration out of range"))
}

pub(crate) fn split_time_total(total: i128, largest: TemporalUnit) -> R<DurationRec> {
    let units = [
        (TemporalUnit::Hour, i128::from(cal::NS_PER_HOUR), 4usize),
        (TemporalUnit::Minute, i128::from(cal::NS_PER_MINUTE), 5),
        (TemporalUnit::Second, i128::from(cal::NS_PER_SECOND), 6),
        (TemporalUnit::Millisecond, 1_000_000, 7),
        (TemporalUnit::Microsecond, 1_000, 8),
        (TemporalUnit::Nanosecond, 1, 9),
    ];
    let sign = total.signum();
    let mut magnitude = total.abs();
    let mut fields = [0i64; 10];
    let start = largest.rank().saturating_sub(TemporalUnit::Hour.rank()) as usize;
    for &(_, unit_ns, index) in units.iter().skip(start) {
        let quotient = magnitude / unit_ns;
        fields[index] = fit_i64(quotient * sign)?;
        magnitude %= unit_ns;
    }
    Ok(DurationRec::from_array(fields))
}

fn add_duration_records(left: DurationRec, right: DurationRec, subtract: bool) -> R<DurationRec> {
    let right = if subtract {
        cal::negate_duration(&right)
    } else {
        right
    };
    let left_fields = left.to_array();
    let right_fields = right.to_array();
    let largest =
        cal::default_largest_unit(&left).larger(cal::default_largest_unit(&right));
    let mut fields = [0i64; 10];
    for index in 0..4 {
        fields[index] = left_fields[index]
            .checked_add(right_fields[index])
            .ok_or_else(|| err(ErrorKind::RangeError, "duration overflow"))?;
    }
    let total = cal::total_time_nanos(&left) + cal::total_time_nanos(&right);
    let time_unit = if largest.is_time() {
        largest
    } else {
        TemporalUnit::Hour
    };
    let time = split_time_total(total, time_unit)?;
    let time_fields = time.to_array();
    fields[4..10].copy_from_slice(&time_fields[4..10]);
    let result = DurationRec::from_array(fields);
    if !cal::is_valid_duration(&result) {
        return Err(err(ErrorKind::RangeError, "invalid duration result"));
    }
    Ok(result)
}

fn duration_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let left = require_duration(vm, this)?;
    let right = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = add_duration_records(left, right, false)?;
    new_duration(vm, result)
}

fn duration_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let left = require_duration(vm, this)?;
    let right = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = add_duration_records(left, right, true)?;
    new_duration(vm, result)
}

fn split_total_duration(total: i128, largest: TemporalUnit) -> R<DurationRec> {
    if matches!(largest, TemporalUnit::Year | TemporalUnit::Month) {
        return Err(err(
            ErrorKind::RangeError,
            "rounding to years/months requires relativeTo",
        ));
    }
    if largest == TemporalUnit::Week {
        let sign = total.signum();
        let magnitude = total.abs();
        let week_ns = i128::from(cal::NS_PER_DAY) * 7;
        let weeks = fit_i64((magnitude / week_ns) * sign)?;
        let remainder = (magnitude % week_ns) * sign;
        let days = fit_i64(remainder / i128::from(cal::NS_PER_DAY))?;
        let remaining = remainder % i128::from(cal::NS_PER_DAY);
        let mut fields = split_time_total(remaining, TemporalUnit::Hour)?.to_array();
        fields[2] = weeks;
        fields[3] = days;
        return Ok(DurationRec::from_array(fields));
    }
    if largest == TemporalUnit::Day {
        let sign = total.signum();
        let magnitude = total.abs();
        let days = fit_i64((magnitude / i128::from(cal::NS_PER_DAY)) * sign)?;
        let remainder = (magnitude % i128::from(cal::NS_PER_DAY)) * sign;
        let mut fields = split_time_total(remainder, TemporalUnit::Hour)?.to_array();
        fields[3] = days;
        return Ok(DurationRec::from_array(fields));
    }
    split_time_total(total, largest)
}

fn duration_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    let options = arg(args, 0);
    let smallest_opt = option_string(vm, host, options, "smallestUnit")?;
    let largest_opt = option_string(vm, host, options, "largestUnit")?;
    let increment_value = option_value(vm, host, options, "roundingIncrement")?;
    let increment = if increment_value.is_undefined() {
        1i64
    } else {
        to_integer_integral(vm, increment_value)?
    };
    if !(1..=1_000_000_000).contains(&increment) {
        return Err(err(
            ErrorKind::RangeError,
            "roundingIncrement must be between 1 and 1e9",
        ));
    }
    let mode_text = option_string(vm, host, options, "roundingMode")?
        .unwrap_or_else(|| "halfExpand".to_owned());
    let mode = RoundingMode::parse(&mode_text)
        .ok_or_else(|| err(ErrorKind::RangeError, "invalid roundingMode"))?;
    let smallest = match smallest_opt.as_deref() {
        None => TemporalUnit::Nanosecond,
        Some(text) => TemporalUnit::parse(text)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid smallestUnit"))?,
    };
    let original_largest = cal::default_largest_unit(&duration);
    let largest = match largest_opt.as_deref() {
        None | Some("auto") => original_largest,
        Some(text) => TemporalUnit::parse(text)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid largestUnit"))?,
    };
    if largest.rank() > smallest.rank() {
        return Err(err(
            ErrorKind::RangeError,
            "largestUnit must be larger than smallestUnit",
        ));
    }
    let relative = parse_relative_option(vm, host, options)?;
    if duration.years != 0 || duration.months != 0 {
        if smallest == TemporalUnit::Nanosecond && increment == 1 && largest_opt.is_none() {
            return new_duration(vm, duration);
        }
        if relative.is_none() {
            return Err(err(
                ErrorKind::RangeError,
                "relativeTo is required for calendar units",
            ));
        }
        let total = duration_epoch_ns(vm, host, duration, relative)?;
        let unit_ns = smallest.nanos_per().or(match smallest {
            TemporalUnit::Day => Some(i128::from(cal::NS_PER_DAY)),
            TemporalUnit::Week => Some(i128::from(cal::NS_PER_DAY) * 7),
            _ => None,
        }).ok_or_else(|| err(ErrorKind::RangeError, "invalid rounding unit"))?;
        let rounded = cal::round_to_increment(total, unit_ns * i128::from(increment), mode);
        let result = split_total_duration(rounded, largest)?;
        return new_duration(vm, result);
    }
    if matches!(largest, TemporalUnit::Year | TemporalUnit::Month) {
        let mut fields = duration.to_array();
        let time_total = cal::total_time_nanos(&duration);
        let unit_ns = smallest
            .nanos_per()
            .or(match smallest {
                TemporalUnit::Day => Some(i128::from(cal::NS_PER_DAY)),
                TemporalUnit::Week => Some(i128::from(cal::NS_PER_DAY) * 7),
                _ => None,
            })
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid rounding unit"))?;
        let rounded = cal::round_to_increment(time_total, unit_ns * i128::from(increment), mode);
        let time_fields = split_time_total(rounded, TemporalUnit::Hour)?.to_array();
        fields[4..10].copy_from_slice(&time_fields[4..10]);
        let result = DurationRec::from_array(fields);
        if !cal::is_valid_duration(&result) {
            return Err(err(ErrorKind::RangeError, "invalid duration result"));
        }
        return new_duration(vm, result);
    }
    let unit_ns = smallest
        .nanos_per()
        .or(match smallest {
            TemporalUnit::Day => Some(i128::from(cal::NS_PER_DAY)),
            TemporalUnit::Week => Some(i128::from(cal::NS_PER_DAY) * 7),
            _ => None,
        })
        .ok_or_else(|| err(ErrorKind::RangeError, "invalid rounding unit"))?;
    let total_ns = duration_epoch_ns(vm, host, duration, None)?;
    let rounded = cal::round_to_increment(total_ns, unit_ns * i128::from(increment), mode);
    let result = split_total_duration(rounded, largest)?;
    if !cal::is_valid_duration(&result) {
        return Err(err(ErrorKind::RangeError, "invalid duration result"));
    }
    new_duration(vm, result)
}

fn duration_total(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    let options = arg(args, 0);
    let unit_text = option_string(vm, host, options, "unit")?
        .ok_or_else(|| err(ErrorKind::RangeError, "unit is required"))?;
    let unit = TemporalUnit::parse(&unit_text)
        .ok_or_else(|| err(ErrorKind::RangeError, "invalid unit"))?;
    let relative = parse_relative_option(vm, host, options)?;
    let calendar_fields =
        duration.years != 0 || duration.months != 0 || duration.weeks != 0;
    let needs_relative = calendar_fields || matches!(unit, TemporalUnit::Year | TemporalUnit::Month);
    if needs_relative && relative.is_none() {
        return Err(err(
            ErrorKind::RangeError,
            "relativeTo is required for calendar units",
        ));
    }
    let total = match unit {
        TemporalUnit::Year | TemporalUnit::Month => {
            let relative_value = relative.unwrap_or(Value::UNDEFINED);
            let (start, _) = plain::relative_date_time(vm, host, relative_value)?;
            let end = cal::add_iso_date(
                start,
                duration.years,
                duration.months,
                duration.weeks,
                duration.days,
            )
            .ok_or_else(|| err(ErrorKind::RangeError, "duration out of range"))?;
            let months = months_between(start, end) as f64;
            if unit == TemporalUnit::Year {
                months / 12.0
            } else {
                months
            }
        }
        _ => {
            let nanos = duration_epoch_ns(vm, host, duration, relative)?;
            if let Some(unit_ns) = unit.nanos_per() {
                nanos as f64 / unit_ns as f64
            } else if unit == TemporalUnit::Day {
                nanos as f64 / cal::NS_PER_DAY as f64
            } else {
                nanos as f64 / (cal::NS_PER_DAY as f64 * 7.0)
            }
        }
    };
    Ok(Value::from_number(total))
}

fn months_between(start: cal::IsoDate, end: cal::IsoDate) -> i64 {
    let mut months = i64::from(end.year - start.year) * 12 + i64::from(end.month - start.month);
    if let Some(candidate) = cal::add_iso_date(start, 0, months, 0, 0) {
        let start_day = cal::iso_to_epoch_days(candidate.year, candidate.month, candidate.day);
        let end_day = cal::iso_to_epoch_days(end.year, end.month, end.day);
        if start_day > end_day {
            months -= 1;
        }
    }
    months
}

fn duration_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = require_duration(vm, this)?;
    let text = cal::format_duration(&duration);
    let string = if text.is_ascii() {
        vm.heap.strings.intern_latin1(text.as_bytes())
    } else {
        vm.heap.strings.intern_str(&text)
    };
    Ok(Value::from_string(string))
}

fn duration_value_of(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "Cannot convert a Temporal.Duration to a primitive value",
    ))
}

/// Installs `Temporal.Duration` and its prototype surface.
pub(crate) fn install_duration(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    let (proto, ctor_id) = match add_constructor(vm, temporal, "Duration", duration_ctor, 0) {
        Ok(value) => value,
        Err(_) => {
            vm.exit_roots(base);
            return;
        }
    };
    add_method_len(vm, ctor_id, "from", duration_from, 1);
    add_method_len(vm, ctor_id, "compare", duration_compare, 2);
    add_method_len(vm, proto, "with", duration_with, 1);
    add_method_len(vm, proto, "negated", negated, 0);
    add_method_len(vm, proto, "abs", abs, 0);
    add_method_len(vm, proto, "add", duration_add, 1);
    add_method_len(vm, proto, "subtract", duration_subtract, 1);
    add_method_len(vm, proto, "round", duration_round, 1);
    add_method_len(vm, proto, "total", duration_total, 1);
    add_method_len(vm, proto, "toString", duration_to_string, 0);
    add_method_len(vm, proto, "toJSON", duration_to_string, 0);
    add_method_len(vm, proto, "valueOf", duration_value_of, 0);
    add_getter(vm, proto, "years", get_years);
    add_getter(vm, proto, "months", get_months);
    add_getter(vm, proto, "weeks", get_weeks);
    add_getter(vm, proto, "days", get_days);
    add_getter(vm, proto, "hours", get_hours);
    add_getter(vm, proto, "minutes", get_minutes);
    add_getter(vm, proto, "seconds", get_seconds);
    add_getter(vm, proto, "milliseconds", get_milliseconds);
    add_getter(vm, proto, "microseconds", get_microseconds);
    add_getter(vm, proto, "nanoseconds", get_nanoseconds);
    add_getter(vm, proto, "sign", get_sign);
    add_getter(vm, proto, "blank", get_blank);
    vm.exit_roots(base);
}
}
pub(crate) use imp::{install_duration, make_duration, split_time_total, to_temporal_duration};
