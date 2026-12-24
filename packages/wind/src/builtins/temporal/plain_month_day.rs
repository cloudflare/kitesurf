// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainMonthDay` builtin.

use temporal_rs::fields::CalendarFields;
use temporal_rs::options::{DisplayCalendar, Overflow};
use temporal_rs::PlainMonthDay;

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{calendar_slot_value, read_date_field_values, read_year_field};
use super::convert::{
    new_date, new_month_day, partial_temporal_object, read_month_day, to_temporal_month_day,
};
use super::error::temporal_error;
use super::options::{calendar_name_option, options_object, overflow_option};
use super::plain::{bool_value, i32_arg, install_type, text_value, u8_arg, value_of};
use super::{TAG_MONTH_DAY, create_instance};

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(
        vm,
        host,
        this,
        month_day_ctor,
        "PlainMonthDay",
        TAG_MONTH_DAY,
        state,
    )
}

fn month_day_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let month = u8_arg(vm, host, args, 0)?;
    let day = u8_arg(vm, host, args, 1)?;
    let calendar = calendar_slot_value(vm, host, arg(args, 2))?;
    let reference_year = if arg(args, 3).is_undefined() {
        None
    } else {
        Some(i32_arg(vm, host, args, 3)?)
    };
    let md =
        PlainMonthDay::new_with_overflow(month, day, calendar, Overflow::Reject, reference_year)
            .map_err(temporal_error)?;
    finish(vm, host, this, &md.to_ixdtf_string(DisplayCalendar::Always))
}

fn month_day_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let md = to_temporal_month_day(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_month_day(vm, &md)
}

fn get_day(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_month_day(vm, this)?.day())))
}

fn get_month_code(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let code = read_month_day(vm, this)?.month_code();
    Ok(text_value(vm, code.as_str()))
}

fn get_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let md = read_month_day(vm, this)?;
    Ok(text_value(vm, md.calendar_id()))
}

fn month_day_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let calendar = md.calendar().clone();
    let fields = read_date_field_values(vm, host, fields_object, &calendar)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let overflow = overflow_option(vm, host, options)?;
    let result = md.with(fields, Some(overflow)).map_err(temporal_error)?;
    new_month_day(vm, &result)
}

fn month_day_equals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    let other = to_temporal_month_day(vm, host, arg(args, 0), None)?;
    Ok(bool_value(md == other))
}

fn month_day_to_plain_date(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    let item = arg(args, 0);
    if !item.is_object() {
        return Err(err(ErrorKind::TypeError, "item must be an object"));
    }
    let year = read_year_field(vm, host, item)?;
    let fields = CalendarFields::new().with_optional_year(year);
    let result = md.to_plain_date(Some(fields)).map_err(temporal_error)?;
    new_date(vm, &result)
}

fn month_day_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let display = calendar_name_option(vm, host, options)?.unwrap_or(DisplayCalendar::Auto);
    Ok(text_value(vm, &md.to_ixdtf_string(display)))
}

fn month_day_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    Ok(text_value(vm, &md.to_ixdtf_string(DisplayCalendar::Auto)))
}

fn month_day_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let md = read_month_day(vm, this)?;
    Ok(text_value(vm, &md.to_ixdtf_string(DisplayCalendar::Auto)))
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("PlainMonthDay", month_day_ctor, 2),
        &[("from", month_day_from, 1)],
        &[
            ("with", month_day_with, 1),
            ("equals", month_day_equals, 1),
            ("toPlainDate", month_day_to_plain_date, 1),
            ("toString", month_day_to_string, 0),
            ("toLocaleString", month_day_to_locale_string, 0),
            ("toJSON", month_day_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("calendarId", get_calendar_id),
            ("day", get_day),
            ("monthCode", get_month_code),
        ],
    );
    vm.exit_roots(base);
}
