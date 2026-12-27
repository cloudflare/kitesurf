// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.Duration` builtin.

use temporal_rs::options::RoundingOptions;
use temporal_rs::partial::PartialDuration;
use temporal_rs::{Duration, Sign};

use crate::builtins::{R, arg, err, to_num};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::convert::{
    duration_state, new_duration, read_duration, relative_to_option, to_partial_duration,
    to_temporal_duration,
};
use super::error::temporal_error;
use super::options::{
    options_object, precision_option, precision_smallest_unit, rounding_increment_option,
    rounding_mode_option, shorthand_object, to_string_options, unit_option,
};
use super::plain::{bool_value, install_type, text_value, value_of};
use super::{TAG_DURATION, create_instance};

#[optimize(size)]
fn duration_field_i64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<i64> {
    let number = to_num(vm, host, value)?;
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(err(
            ErrorKind::RangeError,
            "duration field must be an integer",
        ));
    }
    if number < i64::MIN as f64 || number > i64::MAX as f64 {
        return Err(err(ErrorKind::RangeError, "duration field out of range"));
    }
    Ok(number as i64)
}

#[optimize(size)]
fn duration_field_i128(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<i128> {
    let number = to_num(vm, host, value)?;
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(err(
            ErrorKind::RangeError,
            "duration field must be an integer",
        ));
    }
    if number < i128::MIN as f64 || number > i128::MAX as f64 {
        return Err(err(ErrorKind::RangeError, "duration field out of range"));
    }
    Ok(number as i128)
}

fn ctor_i64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> R<i64> {
    let value = arg(args, index);
    if value.is_undefined() {
        Ok(0)
    } else {
        duration_field_i64(vm, host, value)
    }
}

fn ctor_i128(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> R<i128> {
    let value = arg(args, index);
    if value.is_undefined() {
        Ok(0)
    } else {
        duration_field_i128(vm, host, value)
    }
}

#[optimize(size)]
fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(
        vm,
        host,
        this,
        duration_ctor,
        "Duration",
        TAG_DURATION,
        state,
    )
}

#[optimize(size)]
fn duration_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let years = ctor_i64(vm, host, args, 0)?;
    let months = ctor_i64(vm, host, args, 1)?;
    let weeks = ctor_i64(vm, host, args, 2)?;
    let days = ctor_i64(vm, host, args, 3)?;
    let hours = ctor_i64(vm, host, args, 4)?;
    let minutes = ctor_i64(vm, host, args, 5)?;
    let seconds = ctor_i64(vm, host, args, 6)?;
    let milliseconds = ctor_i64(vm, host, args, 7)?;
    let microseconds = ctor_i128(vm, host, args, 8)?;
    let nanoseconds = ctor_i128(vm, host, args, 9)?;
    let duration = Duration::new(
        years,
        months,
        weeks,
        days,
        hours,
        minutes,
        seconds,
        milliseconds,
        microseconds,
        nanoseconds,
    )
    .map_err(temporal_error)?;
    finish(vm, host, this, &duration_state(&duration))
}

fn duration_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    new_duration(vm, &duration)
}

#[optimize(size)]
fn duration_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_duration(vm, host, arg(args, 0))?;
    let two = to_temporal_duration(vm, host, arg(args, 1))?;
    let options = options_object(vm, host, arg(args, 2))?;
    let relative = relative_to_option(vm, host, options)?;
    let ordering = one.compare(&two, relative).map_err(temporal_error)?;
    Ok(Value::from_i32(match ordering {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }))
}

macro_rules! duration_getter {
    ($name:ident, |$d:ident| $expr:expr) => {
        fn $name(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
            let $d = read_duration(vm, this)?;
            Ok(Value::from_number($expr as f64))
        }
    };
}

duration_getter!(get_years, |d| d.years());
duration_getter!(get_months, |d| d.months());
duration_getter!(get_weeks, |d| d.weeks());
duration_getter!(get_days, |d| d.days());
duration_getter!(get_hours, |d| d.hours());
duration_getter!(get_minutes, |d| d.minutes());
duration_getter!(get_seconds, |d| d.seconds());
duration_getter!(get_milliseconds, |d| d.milliseconds());
duration_getter!(get_microseconds, |d| d.microseconds());
duration_getter!(get_nanoseconds, |d| d.nanoseconds());

fn get_sign(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let sign = match duration.sign() {
        Sign::Positive => 1,
        Sign::Zero => 0,
        Sign::Negative => -1,
    };
    Ok(Value::from_i32(sign))
}

fn get_blank(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(bool_value(read_duration(vm, this)?.is_zero()))
}

#[optimize(size)]
fn duration_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let partial = to_partial_duration(vm, host, arg(args, 0))?;
    if partial == PartialDuration::empty() {
        return Err(err(
            ErrorKind::TypeError,
            "at least one duration property is required",
        ));
    }
    let merged = PartialDuration {
        years: Some(partial.years.unwrap_or(duration.years())),
        months: Some(partial.months.unwrap_or(duration.months())),
        weeks: Some(partial.weeks.unwrap_or(duration.weeks())),
        days: Some(partial.days.unwrap_or(duration.days())),
        hours: Some(partial.hours.unwrap_or(duration.hours())),
        minutes: Some(partial.minutes.unwrap_or(duration.minutes())),
        seconds: Some(partial.seconds.unwrap_or(duration.seconds())),
        milliseconds: Some(partial.milliseconds.unwrap_or(duration.milliseconds())),
        microseconds: Some(partial.microseconds.unwrap_or(duration.microseconds())),
        nanoseconds: Some(partial.nanoseconds.unwrap_or(duration.nanoseconds())),
    };
    let result = Duration::from_partial_duration(merged).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn duration_negated(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    new_duration(vm, &duration.negated())
}

fn duration_abs(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    new_duration(vm, &duration.abs())
}

#[optimize(size)]
fn duration_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let other = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = duration.add(&other).map_err(temporal_error)?;
    new_duration(vm, &result)
}

#[optimize(size)]
fn duration_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let other = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = duration.subtract(&other).map_err(temporal_error)?;
    new_duration(vm, &result)
}

#[optimize(size)]
fn duration_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "roundTo is required"));
    }
    let options = shorthand_object(vm, host, argument, "smallestUnit")?;
    let largest_unit = unit_option(vm, host, options, "largestUnit")?;
    let relative_to = relative_to_option(vm, host, options)?;
    let increment = rounding_increment_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = unit_option(vm, host, options, "smallestUnit")?;
    let mut rounding = RoundingOptions::default();
    rounding.largest_unit = largest_unit;
    rounding.smallest_unit = smallest_unit;
    rounding.rounding_mode = rounding_mode;
    rounding.increment = increment;
    let result = duration
        .round(rounding, relative_to)
        .map_err(temporal_error)?;
    new_duration(vm, &result)
}

#[optimize(size)]
fn duration_total(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "totalOf is required"));
    }
    let options = shorthand_object(vm, host, argument, "unit")?;
    let relative_to = relative_to_option(vm, host, options)?;
    let unit = unit_option(vm, host, options, "unit")?
        .ok_or_else(|| err(ErrorKind::RangeError, "unit option is required"))?;
    let total = duration.total(unit, relative_to).map_err(temporal_error)?;
    Ok(Value::from_number(total.as_inner()))
}

#[optimize(size)]
fn duration_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let precision = precision_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = precision_smallest_unit(vm, host, options)?;
    let string = duration
        .as_temporal_string(to_string_options(precision, smallest_unit, rounding_mode))
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

#[optimize(size)]
fn duration_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let duration = read_duration(vm, this)?;
    let string = duration
        .as_temporal_string(Default::default())
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

#[inline(never)]
#[optimize(size)]
pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("Duration", duration_ctor, 0),
        &[("from", duration_from, 1), ("compare", duration_compare, 2)],
        &[
            ("with", duration_with, 1),
            ("negated", duration_negated, 0),
            ("abs", duration_abs, 0),
            ("add", duration_add, 1),
            ("subtract", duration_subtract, 1),
            ("round", duration_round, 1),
            ("total", duration_total, 1),
            ("toString", duration_to_string, 0),
            ("toLocaleString", duration_to_json, 0),
            ("toJSON", duration_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("years", get_years),
            ("months", get_months),
            ("weeks", get_weeks),
            ("days", get_days),
            ("hours", get_hours),
            ("minutes", get_minutes),
            ("seconds", get_seconds),
            ("milliseconds", get_milliseconds),
            ("microseconds", get_microseconds),
            ("nanoseconds", get_nanoseconds),
            ("sign", get_sign),
            ("blank", get_blank),
        ],
    );
    vm.exit_roots(base);
}
