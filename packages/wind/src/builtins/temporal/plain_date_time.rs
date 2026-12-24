// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainDateTime` builtin.

use temporal_rs::fields::DateTimeFields;
use temporal_rs::options::{Disambiguation, DisplayCalendar};

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{
    calendar_slot_value, check_time_overflow, read_datetime_field_values,
    to_temporal_calendar_identifier,
};
use super::convert::{
    new_date, new_datetime, new_duration, new_time, new_zoned, overflow_for,
    partial_temporal_object, read_datetime, to_temporal_datetime, to_temporal_duration,
    to_temporal_time, to_time_zone_identifier,
};
use super::error::temporal_error;
use super::options::{
    calendar_name_option, difference_settings, enum_option, options_object, overflow_option,
    precision_option, precision_smallest_unit, rounding_mode_option, rounding_options,
    shorthand_object, to_string_options,
};
use super::plain::{bool_value, i32_arg, install_type, text_value, u16_arg, u8_arg, value_of};
use super::{TAG_DATETIME, create_instance};

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(
        vm,
        host,
        this,
        datetime_ctor,
        "PlainDateTime",
        TAG_DATETIME,
        state,
    )
}

fn time_part_u8(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], index: usize) -> R<u8> {
    if arg(args, index).is_undefined() {
        Ok(0)
    } else {
        u8_arg(vm, host, args, index)
    }
}

fn time_part_u16(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<u16> {
    if arg(args, index).is_undefined() {
        Ok(0)
    } else {
        u16_arg(vm, host, args, index)
    }
}

fn datetime_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let year = i32_arg(vm, host, args, 0)?;
    let month = u8_arg(vm, host, args, 1)?;
    let day = u8_arg(vm, host, args, 2)?;
    let hour = time_part_u8(vm, host, args, 3)?;
    let minute = time_part_u8(vm, host, args, 4)?;
    let second = time_part_u8(vm, host, args, 5)?;
    let millisecond = time_part_u16(vm, host, args, 6)?;
    let microsecond = time_part_u16(vm, host, args, 7)?;
    let nanosecond = time_part_u16(vm, host, args, 8)?;
    let calendar = calendar_slot_value(vm, host, arg(args, 9))?;
    let dt = temporal_rs::PlainDateTime::try_new(
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
        microsecond,
        nanosecond,
        calendar,
    )
    .map_err(temporal_error)?;
    let state = dt
        .to_ixdtf_string(Default::default(), DisplayCalendar::Auto)
        .map_err(temporal_error)?;
    finish(vm, host, this, &state)
}

fn datetime_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = to_temporal_datetime(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_datetime(vm, &dt)
}

fn datetime_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_datetime(vm, host, arg(args, 0), None)?;
    let two = to_temporal_datetime(vm, host, arg(args, 1), None)?;
    Ok(Value::from_i32(one.compare_iso(&two) as i32))
}

macro_rules! int_getter {
    ($name:ident, $body:expr) => {
        fn $name(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
            let dt = read_datetime(vm, this)?;
            let f: fn(&temporal_rs::PlainDateTime) -> i64 = $body;
            Ok(Value::from_i32(f(&dt) as i32))
        }
    };
}

int_getter!(get_year, |dt| i64::from(dt.year()));
int_getter!(get_month, |dt| i64::from(dt.month()));
int_getter!(get_day, |dt| i64::from(dt.day()));
int_getter!(get_hour, |dt| i64::from(dt.hour()));
int_getter!(get_minute, |dt| i64::from(dt.minute()));
int_getter!(get_second, |dt| i64::from(dt.second()));
int_getter!(get_millisecond, |dt| i64::from(dt.millisecond()));
int_getter!(get_microsecond, |dt| i64::from(dt.microsecond()));
int_getter!(get_nanosecond, |dt| i64::from(dt.nanosecond()));
int_getter!(get_day_of_week, |dt| i64::from(dt.day_of_week()));
int_getter!(get_day_of_year, |dt| i64::from(dt.day_of_year()));
int_getter!(get_days_in_week, |dt| i64::from(dt.days_in_week()));
int_getter!(get_days_in_month, |dt| i64::from(dt.days_in_month()));
int_getter!(get_days_in_year, |dt| i64::from(dt.days_in_year()));
int_getter!(get_months_in_year, |dt| i64::from(dt.months_in_year()));

fn get_month_code(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let code = read_datetime(vm, this)?.month_code();
    Ok(text_value(vm, code.as_str()))
}

fn get_week_of_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(match read_datetime(vm, this)?.week_of_year() {
        Some(value) => Value::from_i32(i32::from(value)),
        None => Value::UNDEFINED,
    })
}

fn get_year_of_week(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(match read_datetime(vm, this)?.year_of_week() {
        Some(value) => Value::from_i32(value),
        None => Value::UNDEFINED,
    })
}

fn get_in_leap_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(bool_value(read_datetime(vm, this)?.in_leap_year()))
}

fn get_era(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_datetime(vm, this)?.era() {
        Some(value) => text_value(vm, value.as_str()),
        None => Value::UNDEFINED,
    })
}

fn get_era_year(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_datetime(vm, this)?.era_year() {
        Some(value) => Value::from_i32(value),
        None => Value::UNDEFINED,
    })
}

fn get_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    Ok(text_value(vm, dt.calendar().identifier()))
}

fn datetime_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let calendar = dt.calendar().clone();
    let (calendar_fields, time, negative) =
        read_datetime_field_values(vm, host, fields_object, &calendar)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let overflow = overflow_option(vm, host, options)?;
    check_time_overflow(negative, overflow)?;
    let fields = DateTimeFields {
        calendar_fields,
        time,
    };
    let result = dt.with(fields, Some(overflow)).map_err(temporal_error)?;
    new_datetime(vm, &result)
}

fn datetime_with_plain_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let time = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(to_temporal_time(vm, host, arg(args, 0), None)?)
    };
    let result = dt.with_time(time).map_err(temporal_error)?;
    new_datetime(vm, &result)
}

fn datetime_with_calendar(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let calendar = to_temporal_calendar_identifier(vm, host, arg(args, 0))?;
    new_datetime(vm, &dt.with_calendar(calendar))
}

fn datetime_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let overflow = overflow_for(vm, host, Some(arg(args, 1)))?;
    let result = if subtract {
        dt.subtract(&duration, Some(overflow))
    } else {
        dt.add(&duration, Some(overflow))
    }
    .map_err(temporal_error)?;
    new_datetime(vm, &result)
}

fn datetime_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    datetime_add_impl(vm, host, this, args, false)
}

fn datetime_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    datetime_add_impl(vm, host, this, args, true)
}

fn datetime_until(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let other = to_temporal_datetime(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = dt.until(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn datetime_since(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let other = to_temporal_datetime(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = dt.since(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn datetime_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "options argument is required"));
    }
    let options = shorthand_object(vm, host, argument, "smallestUnit")?;
    let rounding = rounding_options(vm, host, options)?;
    let result = dt.round(rounding).map_err(temporal_error)?;
    new_datetime(vm, &result)
}

fn datetime_equals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let other = to_temporal_datetime(vm, host, arg(args, 0), None)?;
    Ok(bool_value(dt == other))
}

fn datetime_to_plain_date(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    new_date(vm, &dt.to_plain_date())
}

fn datetime_to_plain_time(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    new_time(vm, &dt.to_plain_time())
}

fn datetime_to_zoned_date_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let time_zone = to_time_zone_identifier(vm, host, arg(args, 0))?;
    let options = options_object(vm, host, arg(args, 1))?;
    let disambiguation = enum_option::<Disambiguation>(
        vm,
        host,
        options,
        "disambiguation",
        "invalid disambiguation option",
    )?
    .unwrap_or(Disambiguation::Compatible);
    let result = dt
        .to_zoned_date_time(time_zone, disambiguation)
        .map_err(temporal_error)?;
    new_zoned(vm, &result)
}

fn datetime_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let display = calendar_name_option(vm, host, options)?.unwrap_or(DisplayCalendar::Auto);
    let precision = precision_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = precision_smallest_unit(vm, host, options)?;
    let string = dt
        .to_ixdtf_string(
            to_string_options(precision, smallest_unit, rounding_mode),
            display,
        )
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

fn datetime_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let string = dt
        .to_ixdtf_string(Default::default(), DisplayCalendar::Auto)
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

fn datetime_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let dt = read_datetime(vm, this)?;
    let string = dt
        .to_ixdtf_string(Default::default(), DisplayCalendar::Auto)
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("PlainDateTime", datetime_ctor, 3),
        &[("from", datetime_from, 1), ("compare", datetime_compare, 2)],
        &[
            ("with", datetime_with, 1),
            ("withPlainTime", datetime_with_plain_time, 0),
            ("withCalendar", datetime_with_calendar, 1),
            ("add", datetime_add, 1),
            ("subtract", datetime_subtract, 1),
            ("until", datetime_until, 1),
            ("since", datetime_since, 1),
            ("round", datetime_round, 1),
            ("equals", datetime_equals, 1),
            ("toPlainDate", datetime_to_plain_date, 0),
            ("toPlainTime", datetime_to_plain_time, 0),
            ("toZonedDateTime", datetime_to_zoned_date_time, 1),
            ("toString", datetime_to_string, 0),
            ("toLocaleString", datetime_to_locale_string, 0),
            ("toJSON", datetime_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("calendarId", get_calendar_id),
            ("era", get_era),
            ("eraYear", get_era_year),
            ("year", get_year),
            ("month", get_month),
            ("monthCode", get_month_code),
            ("day", get_day),
            ("dayOfWeek", get_day_of_week),
            ("dayOfYear", get_day_of_year),
            ("weekOfYear", get_week_of_year),
            ("yearOfWeek", get_year_of_week),
            ("daysInWeek", get_days_in_week),
            ("daysInMonth", get_days_in_month),
            ("daysInYear", get_days_in_year),
            ("monthsInYear", get_months_in_year),
            ("inLeapYear", get_in_leap_year),
            ("hour", get_hour),
            ("minute", get_minute),
            ("second", get_second),
            ("millisecond", get_millisecond),
            ("microsecond", get_microsecond),
            ("nanosecond", get_nanosecond),
        ],
    );
    vm.exit_roots(base);
}
