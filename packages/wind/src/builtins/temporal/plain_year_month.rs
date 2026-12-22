// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainYearMonth` builtin.

use temporal_rs::fields::CalendarFields;
use temporal_rs::options::DisplayCalendar;
use temporal_rs::PlainYearMonth;

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{calendar_slot_value, read_day_field, read_year_month_field_values};
use super::convert::{
    new_date, new_duration, new_year_month, overflow_for, partial_temporal_object, read_year_month,
    to_temporal_duration, to_temporal_year_month,
};
use super::error::temporal_error;
use super::options::{calendar_name_option, difference_settings, options_object, overflow_option};
use super::plain::{bool_value, i32_arg, install_type, text_value, u8_arg, value_of};
use super::{TAG_YEAR_MONTH, create_instance};

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(
        vm,
        host,
        this,
        year_month_ctor,
        "PlainYearMonth",
        TAG_YEAR_MONTH,
        state,
    )
}

fn year_month_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let year = i32_arg(vm, host, args, 0)?;
    let month = u8_arg(vm, host, args, 1)?;
    let calendar = calendar_slot_value(vm, host, arg(args, 2))?;
    let reference_day = if arg(args, 3).is_undefined() {
        None
    } else {
        Some(u8_arg(vm, host, args, 3)?)
    };
    let ym = PlainYearMonth::new_with_overflow(
        year,
        month,
        reference_day,
        calendar,
        temporal_rs::options::Overflow::Reject,
    )
    .map_err(temporal_error)?;
    finish(vm, host, this, &ym.to_ixdtf_string(DisplayCalendar::Always))
}

fn year_month_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = to_temporal_year_month(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_year_month(vm, &ym)
}

fn year_month_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_year_month(vm, host, arg(args, 0), None)?;
    let two = to_temporal_year_month(vm, host, arg(args, 1), None)?;
    Ok(Value::from_i32(one.compare_iso(&two) as i32))
}

fn get_year(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(read_year_month(vm, this)?.year()))
}

fn get_month(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_year_month(vm, this)?.month(),
    )))
}

fn get_month_code(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let code = read_year_month(vm, this)?.month_code();
    Ok(text_value(vm, code.as_str()))
}

fn get_days_in_month(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_year_month(vm, this)?.days_in_month(),
    )))
}

fn get_days_in_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_year_month(vm, this)?.days_in_year(),
    )))
}

fn get_months_in_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_year_month(vm, this)?.months_in_year(),
    )))
}

fn get_in_leap_year(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(bool_value(read_year_month(vm, this)?.in_leap_year()))
}

fn get_era(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_year_month(vm, this)?.era() {
        Some(value) => text_value(vm, value.as_str()),
        None => Value::UNDEFINED,
    })
}

fn get_era_year(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(match read_year_month(vm, this)?.era_year() {
        Some(value) => Value::from_i32(value),
        None => Value::UNDEFINED,
    })
}

fn get_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    Ok(text_value(vm, ym.calendar_id()))
}

fn year_month_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let calendar = ym.calendar().clone();
    let fields = read_year_month_field_values(vm, host, fields_object, &calendar)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let overflow = overflow_option(vm, host, options)?;
    let result = ym.with(fields, Some(overflow)).map_err(temporal_error)?;
    new_year_month(vm, &result)
}

fn year_month_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let overflow = overflow_for(vm, host, Some(arg(args, 1)))?;
    let result = if subtract {
        ym.subtract(&duration, overflow)
    } else {
        ym.add(&duration, overflow)
    }
    .map_err(temporal_error)?;
    new_year_month(vm, &result)
}

fn year_month_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    year_month_add_impl(vm, host, this, args, false)
}

fn year_month_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    year_month_add_impl(vm, host, this, args, true)
}

fn year_month_until(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let other = to_temporal_year_month(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = ym.until(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn year_month_since(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let other = to_temporal_year_month(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = ym.since(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn year_month_equals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let other = to_temporal_year_month(vm, host, arg(args, 0), None)?;
    Ok(bool_value(ym == other))
}

fn year_month_to_plain_date(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let item = arg(args, 0);
    if !item.is_object() {
        return Err(err(ErrorKind::TypeError, "item must be an object"));
    }
    let day = read_day_field(vm, host, item)?;
    let fields = CalendarFields::new().with_optional_day(day);
    let result = ym.to_plain_date(Some(fields)).map_err(temporal_error)?;
    new_date(vm, &result)
}

fn year_month_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let display = calendar_name_option(vm, host, options)?.unwrap_or(DisplayCalendar::Auto);
    Ok(text_value(vm, &ym.to_ixdtf_string(display)))
}

fn year_month_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    Ok(text_value(vm, &ym.to_ixdtf_string(DisplayCalendar::Auto)))
}

fn year_month_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let ym = read_year_month(vm, this)?;
    Ok(text_value(vm, &ym.to_ixdtf_string(DisplayCalendar::Auto)))
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("PlainYearMonth", year_month_ctor, 2),
        &[
            ("from", year_month_from, 1),
            ("compare", year_month_compare, 2),
        ],
        &[
            ("with", year_month_with, 1),
            ("add", year_month_add, 1),
            ("subtract", year_month_subtract, 1),
            ("until", year_month_until, 1),
            ("since", year_month_since, 1),
            ("equals", year_month_equals, 1),
            ("toPlainDate", year_month_to_plain_date, 1),
            ("toString", year_month_to_string, 0),
            ("toLocaleString", year_month_to_locale_string, 0),
            ("toJSON", year_month_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("calendarId", get_calendar_id),
            ("era", get_era),
            ("eraYear", get_era_year),
            ("year", get_year),
            ("month", get_month),
            ("monthCode", get_month_code),
            ("daysInMonth", get_days_in_month),
            ("daysInYear", get_days_in_year),
            ("monthsInYear", get_months_in_year),
            ("inLeapYear", get_in_leap_year),
        ],
    );
    vm.exit_roots(base);
}
