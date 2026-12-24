// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainDate` builtin.

use temporal_rs::PlainDate;
use temporal_rs::options::DisplayCalendar;

use crate::builtins::{R, arg};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{calendar_slot_value, read_date_field_values, to_temporal_calendar_identifier};
use super::convert::{
    new_date, new_datetime, new_month_day, new_year_month, new_zoned, overflow_for,
    partial_temporal_object, read_date, to_temporal_date, to_temporal_duration, to_temporal_time,
    to_time_zone_identifier,
};
use super::error::temporal_error;
use super::options::{
    calendar_name_option, difference_settings, options_object, overflow_option, property,
};
use super::plain::{bool_value, i32_arg, install_type, text_value, u8_arg, value_of};
use super::{TAG_DATE, create_instance};

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(vm, host, this, date_ctor, "PlainDate", TAG_DATE, state)
}

fn date_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let year = i32_arg(vm, host, args, 0)?;
    let month = u8_arg(vm, host, args, 1)?;
    let day = u8_arg(vm, host, args, 2)?;
    let calendar = calendar_slot_value(vm, host, arg(args, 3))?;
    let date = PlainDate::try_new(year, month, day, calendar).map_err(temporal_error)?;
    finish(vm, host, this, &date.to_ixdtf_string(DisplayCalendar::Auto))
}

fn date_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let date = to_temporal_date(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_date(vm, &date)
}

fn date_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_date(vm, host, arg(args, 0), None)?;
    let two = to_temporal_date(vm, host, arg(args, 1), None)?;
    Ok(Value::from_i32(one.compare_iso(&two) as i32))
}

fn date_year(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(read_date(vm, this)?.year()))
}

fn date_month(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_date(vm, this)?.month())))
}

fn date_month_code(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let code = read_date(vm, this)?.month_code();
    Ok(text_value(vm, code.as_str()))
}

fn date_day(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_date(vm, this)?.day())))
}

fn date_day_of_week(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.day_of_week(),
    )))
}

fn date_day_of_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.day_of_year(),
    )))
}

fn date_week_of_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(match read_date(vm, this)?.week_of_year() {
        Some(value) => Value::from_i32(i32::from(value)),
        None => Value::UNDEFINED,
    })
}

fn date_year_of_week(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(match read_date(vm, this)?.year_of_week() {
        Some(value) => Value::from_i32(value),
        None => Value::UNDEFINED,
    })
}

fn date_days_in_week(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.days_in_week(),
    )))
}

fn date_days_in_month(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.days_in_month(),
    )))
}

fn date_days_in_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.days_in_year(),
    )))
}

fn date_months_in_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_date(vm, this)?.months_in_year(),
    )))
}

fn date_in_leap_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(bool_value(read_date(vm, this)?.in_leap_year()))
}

fn date_era(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_date(vm, this)?.era() {
        Some(value) => text_value(vm, value.as_str()),
        None => Value::UNDEFINED,
    })
}

fn date_era_year(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_date(vm, this)?.era_year() {
        Some(value) => Value::from_i32(value),
        None => Value::UNDEFINED,
    })
}

fn date_calendar_id(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    Ok(text_value(vm, date.calendar().identifier()))
}

fn date_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let date = read_date(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let calendar = date.calendar().clone();
    let fields = read_date_field_values(vm, host, fields_object, &calendar)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let overflow = overflow_option(vm, host, options)?;
    let result = date.with(fields, Some(overflow)).map_err(temporal_error)?;
    new_date(vm, &result)
}

fn date_with_calendar(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let calendar = to_temporal_calendar_identifier(vm, host, arg(args, 0))?;
    new_date(vm, &date.with_calendar(calendar))
}

fn date_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let date = read_date(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let overflow = overflow_for(vm, host, Some(arg(args, 1)))?;
    let result = if subtract {
        date.subtract(&duration, Some(overflow))
    } else {
        date.add(&duration, Some(overflow))
    }
    .map_err(temporal_error)?;
    new_date(vm, &result)
}

fn date_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    date_add_impl(vm, host, this, args, false)
}

fn date_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    date_add_impl(vm, host, this, args, true)
}

fn date_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let date = read_date(vm, this)?;
    let other = to_temporal_date(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = date.until(&other, settings).map_err(temporal_error)?;
    super::convert::new_duration(vm, &result)
}

fn date_since(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let date = read_date(vm, this)?;
    let other = to_temporal_date(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = date.since(&other, settings).map_err(temporal_error)?;
    super::convert::new_duration(vm, &result)
}

fn date_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let date = read_date(vm, this)?;
    let other = to_temporal_date(vm, host, arg(args, 0), None)?;
    Ok(bool_value(date == other))
}

fn date_to_plain_date_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let time = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(to_temporal_time(vm, host, arg(args, 0), None)?)
    };
    let result = date.to_plain_date_time(time).map_err(temporal_error)?;
    new_datetime(vm, &result)
}

fn date_to_plain_year_month(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let result = date.to_plain_year_month().map_err(temporal_error)?;
    new_year_month(vm, &result)
}

fn date_to_plain_month_day(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let result = date.to_plain_month_day().map_err(temporal_error)?;
    new_month_day(vm, &result)
}

fn date_to_zoned_date_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let item = arg(args, 0);
    let (time_zone, plain_time) = if item.is_object() {
        let time_zone_like = property(vm, host, Some(item), "timeZone")?;
        if time_zone_like.is_undefined() {
            (to_time_zone_identifier(vm, host, item)?, None)
        } else {
            let zone = to_time_zone_identifier(vm, host, time_zone_like)?;
            let plain_time_like = property(vm, host, Some(item), "plainTime")?;
            let time = if plain_time_like.is_undefined() {
                None
            } else {
                Some(to_temporal_time(vm, host, plain_time_like, None)?)
            };
            (zone, time)
        }
    } else {
        (to_time_zone_identifier(vm, host, item)?, None)
    };
    let result = date
        .to_zoned_date_time(time_zone, plain_time)
        .map_err(temporal_error)?;
    new_zoned(vm, &result)
}

fn date_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let display = calendar_name_option(vm, host, options)?.unwrap_or(DisplayCalendar::Auto);
    Ok(text_value(vm, &date.to_ixdtf_string(display)))
}

fn date_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    Ok(text_value(vm, &date.to_ixdtf_string(DisplayCalendar::Auto)))
}

fn date_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let date = read_date(vm, this)?;
    Ok(text_value(vm, &date.to_ixdtf_string(DisplayCalendar::Auto)))
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("PlainDate", date_ctor, 3),
        &[("from", date_from, 1), ("compare", date_compare, 2)],
        &[
            ("with", date_with, 1),
            ("withCalendar", date_with_calendar, 1),
            ("add", date_add, 1),
            ("subtract", date_subtract, 1),
            ("until", date_until, 1),
            ("since", date_since, 1),
            ("equals", date_equals, 1),
            ("toPlainDateTime", date_to_plain_date_time, 0),
            ("toPlainYearMonth", date_to_plain_year_month, 0),
            ("toPlainMonthDay", date_to_plain_month_day, 0),
            ("toZonedDateTime", date_to_zoned_date_time, 1),
            ("toString", date_to_string, 0),
            ("toLocaleString", date_to_locale_string, 0),
            ("toJSON", date_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("calendarId", date_calendar_id),
            ("era", date_era),
            ("eraYear", date_era_year),
            ("year", date_year),
            ("month", date_month),
            ("monthCode", date_month_code),
            ("day", date_day),
            ("dayOfWeek", date_day_of_week),
            ("dayOfYear", date_day_of_year),
            ("weekOfYear", date_week_of_year),
            ("yearOfWeek", date_year_of_week),
            ("daysInWeek", date_days_in_week),
            ("daysInMonth", date_days_in_month),
            ("daysInYear", date_days_in_year),
            ("monthsInYear", date_months_in_year),
            ("inLeapYear", date_in_leap_year),
        ],
    );
    vm.exit_roots(base);
}
