// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainTime` builtin.

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::calendar::{check_time_overflow, read_time_field_values};
use super::convert::{
    new_duration, new_time, partial_temporal_object, read_time, to_temporal_duration,
    to_temporal_time,
};
use super::error::temporal_error;
use super::options::{
    difference_settings, options_object, overflow_option, precision_option,
    precision_smallest_unit, rounding_mode_option, rounding_options, shorthand_object,
    to_string_options,
};
use super::plain::{bool_value, install_type, u16_arg, u8_arg, value_of};
use super::{TAG_TIME, create_instance};

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(vm, host, this, time_ctor, "PlainTime", TAG_TIME, state)
}

fn time_ctor_arg_u8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> R<u8> {
    if arg(args, index).is_undefined() {
        Ok(0)
    } else {
        u8_arg(vm, host, args, index)
    }
}

fn time_ctor_arg_u16(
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

fn time_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let hour = time_ctor_arg_u8(vm, host, args, 0)?;
    let minute = time_ctor_arg_u8(vm, host, args, 1)?;
    let second = time_ctor_arg_u8(vm, host, args, 2)?;
    let millisecond = time_ctor_arg_u16(vm, host, args, 3)?;
    let microsecond = time_ctor_arg_u16(vm, host, args, 4)?;
    let nanosecond = time_ctor_arg_u16(vm, host, args, 5)?;
    let time =
        temporal_rs::PlainTime::try_new(hour, minute, second, millisecond, microsecond, nanosecond)
            .map_err(temporal_error)?;
    let state = time
        .to_ixdtf_string(Default::default())
        .map_err(temporal_error)?;
    finish(vm, host, this, &state)
}

fn time_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let time = to_temporal_time(vm, host, arg(args, 0), Some(arg(args, 1)))?;
    new_time(vm, &time)
}

fn time_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_time(vm, host, arg(args, 0), None)?;
    let two = to_temporal_time(vm, host, arg(args, 1), None)?;
    Ok(Value::from_i32(one.cmp(&two) as i32))
}

fn get_hour(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_time(vm, this)?.hour())))
}

fn get_minute(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_time(vm, this)?.minute())))
}

fn get_second(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(read_time(vm, this)?.second())))
}

fn get_millisecond(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_time(vm, this)?.millisecond(),
    )))
}

fn get_microsecond(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_time(vm, this)?.microsecond(),
    )))
}

fn get_nanosecond(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    Ok(Value::from_i32(i32::from(
        read_time(vm, this)?.nanosecond(),
    )))
}

fn time_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let time = read_time(vm, this)?;
    let fields_object = partial_temporal_object(vm, host, arg(args, 0))?;
    let (partial, negative) = read_time_field_values(vm, host, fields_object)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let overflow = overflow_option(vm, host, options)?;
    check_time_overflow(negative, overflow)?;
    let result = time.with(partial, Some(overflow)).map_err(temporal_error)?;
    new_time(vm, &result)
}

fn time_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let time = read_time(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = if subtract {
        time.subtract(&duration)
    } else {
        time.add(&duration)
    }
    .map_err(temporal_error)?;
    new_time(vm, &result)
}

fn time_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    time_add_impl(vm, host, this, args, false)
}

fn time_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    time_add_impl(vm, host, this, args, true)
}

fn time_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let time = read_time(vm, this)?;
    let other = to_temporal_time(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = time.until(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn time_since(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let time = read_time(vm, this)?;
    let other = to_temporal_time(vm, host, arg(args, 0), None)?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = time.since(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn time_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let time = read_time(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "options argument is required"));
    }
    let options = shorthand_object(vm, host, argument, "smallestUnit")?;
    let rounding = rounding_options(vm, host, options)?;
    let result = time.round(rounding).map_err(temporal_error)?;
    new_time(vm, &result)
}

fn time_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let time = read_time(vm, this)?;
    let other = to_temporal_time(vm, host, arg(args, 0), None)?;
    Ok(bool_value(time == other))
}

fn time_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let time = read_time(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let precision = precision_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = precision_smallest_unit(vm, host, options)?;
    let string = time
        .to_ixdtf_string(to_string_options(precision, smallest_unit, rounding_mode))
        .map_err(temporal_error)?;
    Ok(super::plain::text_value(vm, &string))
}

fn time_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let time = read_time(vm, this)?;
    let string = time
        .to_ixdtf_string(Default::default())
        .map_err(temporal_error)?;
    Ok(super::plain::text_value(vm, &string))
}

fn time_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let time = read_time(vm, this)?;
    let string = time
        .to_ixdtf_string(Default::default())
        .map_err(temporal_error)?;
    Ok(super::plain::text_value(vm, &string))
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("PlainTime", time_ctor, 0),
        &[("from", time_from, 1), ("compare", time_compare, 2)],
        &[
            ("with", time_with, 1),
            ("add", time_add, 1),
            ("subtract", time_subtract, 1),
            ("until", time_until, 1),
            ("since", time_since, 1),
            ("round", time_round, 1),
            ("equals", time_equals, 1),
            ("toString", time_to_string, 0),
            ("toLocaleString", time_to_locale_string, 0),
            ("toJSON", time_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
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
