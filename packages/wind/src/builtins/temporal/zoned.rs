// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.ZonedDateTime` builtin.

use temporal_rs::fields::ZonedDateTimeFields;
use temporal_rs::options::{DisplayCalendar, DisplayOffset, DisplayTimeZone};
use temporal_rs::provider::TransitionDirection;
use temporal_rs::ZonedDateTime;

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{
    calendar_slot_value, check_time_overflow, read_zoned_local_field_values,
    to_temporal_calendar_identifier,
};
use super::convert::{
    bigint_arg_i128, constructor_time_zone, new_date, new_datetime, new_duration, new_instant,
    new_time, new_zoned, overflow_for, partial_temporal_object, read_zoned, to_temporal_duration,
    to_temporal_time, to_temporal_zoned, to_time_zone_identifier, zoned_with_options,
};
use super::error::temporal_error;
use super::options::{
    calendar_name_option, difference_settings, enum_option, offset_display_option, options_object,
    precision_option, precision_smallest_unit, rounding_mode_option, rounding_options,
    shorthand_object, time_zone_name_option, to_string_options,
};
use super::plain::{bool_value, install_type, text_value, value_of};
use super::{TAG_ZONED, create_instance};

#[optimize(size)]
fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, zdt: &ZonedDateTime) -> R<Value> {
    let state = super::convert::zoned_state(zdt)?;
    create_instance(
        vm,
        host,
        this,
        zoned_ctor,
        "ZonedDateTime",
        TAG_ZONED,
        &state,
    )
}

fn zoned_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let ns = bigint_arg_i128(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let time_zone = constructor_time_zone(vm, host, arg(args, 1))?;
    let calendar = calendar_slot_value(vm, host, arg(args, 2))?;
    let zdt = ZonedDateTime::try_new(ns, time_zone, calendar).map_err(temporal_error)?;
    finish(vm, host, this, &zdt)
}

fn zoned_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let zdt = to_temporal_zoned(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_zoned(vm, &zdt)
}

#[optimize(size)]
fn zoned_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_zoned(vm, host, arg(args, 0), None)?;
    let two = to_temporal_zoned(vm, host, arg(args, 1), None)?;
    Ok(Value::from_i32(one.compare_instant(&two) as i32))
}

#[optimize(size)]
fn zoned_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let calendar = zdt.calendar().clone();
    let (fields, time, offset, negative) =
        read_zoned_local_field_values(vm, host, fields_object, &calendar)?;
    let (disambiguation, offset_mode, overflow) = zoned_with_options(vm, host, Some(arg(args, 1)))?;
    check_time_overflow(negative, overflow)?;
    let zdt_fields = ZonedDateTimeFields {
        calendar_fields: fields,
        time,
        offset,
    };
    let result = zdt
        .with(
            zdt_fields,
            Some(disambiguation),
            Some(offset_mode),
            Some(overflow),
        )
        .map_err(temporal_error)?;
    new_zoned(vm, &result)
}

#[optimize(size)]
fn zoned_with_plain_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let time = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(to_temporal_time(vm, host, arg(args, 0), None)?)
    };
    let result = zdt.with_plain_time(time).map_err(temporal_error)?;
    new_zoned(vm, &result)
}

#[optimize(size)]
fn zoned_with_time_zone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let time_zone = to_time_zone_identifier(vm, host, arg(args, 0))?;
    let result = zdt.with_timezone(time_zone).map_err(temporal_error)?;
    new_zoned(vm, &result)
}

#[optimize(size)]
fn zoned_with_calendar(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let calendar = to_temporal_calendar_identifier(vm, host, arg(args, 0))?;
    new_zoned(vm, &zdt.with_calendar(calendar))
}

#[optimize(size)]
fn zoned_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let overflow = overflow_for(vm, host, Some(arg(args, 1)))?;
    let result = if subtract {
        zdt.subtract(&duration, Some(overflow))
    } else {
        zdt.add(&duration, Some(overflow))
    }
    .map_err(temporal_error)?;
    new_zoned(vm, &result)
}

fn zoned_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_add_impl(vm, host, this, args, false)
}

fn zoned_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    zoned_add_impl(vm, host, this, args, true)
}

fn zoned_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let other = to_temporal_zoned(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = zdt.until(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn zoned_since(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let other = to_temporal_zoned(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = zdt.since(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

#[optimize(size)]
fn zoned_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "options argument is required"));
    }
    let options = shorthand_object(vm, host, argument, "smallestUnit")?;
    let rounding = rounding_options(vm, host, options)?;
    let result = zdt.round(rounding).map_err(temporal_error)?;
    new_zoned(vm, &result)
}

#[optimize(size)]
fn zoned_equals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let other = to_temporal_zoned(vm, host, arg(args, 0), None)?;
    Ok(bool_value(zdt.equals(&other).map_err(temporal_error)?))
}

#[optimize(size)]
fn zoned_start_of_day(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let result = zdt.start_of_day().map_err(temporal_error)?;
    new_zoned(vm, &result)
}

#[optimize(size)]
fn zoned_get_time_zone_transition(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "direction is required"));
    }
    let options = shorthand_object(vm, host, argument, "direction")?;
    let direction = enum_option::<TransitionDirection>(
        vm,
        host,
        options,
        "direction",
        "invalid direction option",
    )?
    .ok_or_else(|| err(ErrorKind::RangeError, "direction is required"))?;
    match zdt
        .get_time_zone_transition(direction)
        .map_err(temporal_error)?
    {
        Some(result) => new_zoned(vm, &result),
        None => Ok(Value::NULL),
    }
}

fn zoned_to_instant(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    new_instant(vm, &zdt.to_instant())
}

fn zoned_to_plain_date(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    new_date(vm, &zdt.to_plain_date())
}

fn zoned_to_plain_time(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    new_time(vm, &zdt.to_plain_time())
}

fn zoned_to_plain_date_time(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    new_datetime(vm, &zdt.to_plain_date_time())
}

#[optimize(size)]
fn zoned_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let display_calendar =
        calendar_name_option(vm, host, options)?.unwrap_or(DisplayCalendar::Auto);
    let precision = precision_option(vm, host, options)?;
    let display_offset = offset_display_option(vm, host, options)?.unwrap_or(DisplayOffset::Auto);
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = precision_smallest_unit(vm, host, options)?;
    let display_time_zone =
        time_zone_name_option(vm, host, options)?.unwrap_or(DisplayTimeZone::Auto);
    let string = zdt
        .to_ixdtf_string(
            display_offset,
            display_time_zone,
            display_calendar,
            to_string_options(precision, smallest_unit, rounding_mode),
        )
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

#[optimize(size)]
fn zoned_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let zdt = read_zoned(vm, this)?;
    let string = zdt
        .to_ixdtf_string(
            DisplayOffset::Auto,
            DisplayTimeZone::Auto,
            DisplayCalendar::Auto,
            Default::default(),
        )
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

#[inline(never)]
#[optimize(size)]
pub(crate) fn install_zoned(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("ZonedDateTime", zoned_ctor, 2),
        &[("from", zoned_from, 1), ("compare", zoned_compare, 2)],
        &[
            ("with", zoned_with, 1),
            ("withPlainTime", zoned_with_plain_time, 0),
            ("withTimeZone", zoned_with_time_zone, 1),
            ("withCalendar", zoned_with_calendar, 1),
            ("add", zoned_add, 1),
            ("subtract", zoned_subtract, 1),
            ("until", zoned_until, 1),
            ("since", zoned_since, 1),
            ("round", zoned_round, 1),
            ("equals", zoned_equals, 1),
            ("startOfDay", zoned_start_of_day, 0),
            ("getTimeZoneTransition", zoned_get_time_zone_transition, 1),
            ("toInstant", zoned_to_instant, 0),
            ("toPlainDate", zoned_to_plain_date, 0),
            ("toPlainTime", zoned_to_plain_time, 0),
            ("toPlainDateTime", zoned_to_plain_date_time, 0),
            ("toString", zoned_to_string, 0),
            ("toLocaleString", zoned_to_json, 0),
            ("toJSON", zoned_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        super::dispatch::ZONED_GETTERS,
    );
    vm.exit_roots(base);
}
