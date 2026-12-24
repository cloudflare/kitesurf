// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.Instant` builtin.

use temporal_rs::Instant;

use crate::builtins::{R, arg, err, to_num};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::convert::{
    bigint_arg_i128, new_duration, new_instant, new_zoned, read_instant, to_temporal_duration,
    to_temporal_instant, to_time_zone_identifier,
};
use super::error::temporal_error;
use super::options::{
    options_object, precision_option, precision_smallest_unit, property, rounding_mode_option,
    rounding_options, shorthand_object, to_string_options,
};
use super::options::difference_settings;
use super::plain::{bool_value, install_type, text_value, value_of};
use super::{TAG_INSTANT, create_instance};

pub(crate) fn create_instant_value(vm: &mut Vm, ns: i128) -> R<Value> {
    new_instant(vm, &Instant::try_new(ns).map_err(temporal_error)?)
}

fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, state: &str) -> R<Value> {
    create_instance(vm, host, this, instant_ctor, "Instant", TAG_INSTANT, state)
}

fn instant_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ns = bigint_arg_i128(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let instant = Instant::try_new(ns).map_err(temporal_error)?;
    finish(vm, host, this, &instant.as_i128().to_string())
}

fn instant_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = to_temporal_instant(vm, host, arg(args, 0))?;
    new_instant(vm, &instant)
}

fn instant_from_epoch_milliseconds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let number = to_num(vm, host, arg(args, 0))?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 8_640_000_000_000_000.0 {
        return Err(err(
            ErrorKind::RangeError,
            "epochMilliseconds is out of range",
        ));
    }
    let instant = Instant::from_epoch_milliseconds(number as i64).map_err(temporal_error)?;
    new_instant(vm, &instant)
}

fn instant_from_epoch_nanoseconds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let ns = bigint_arg_i128(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let instant = Instant::try_new(ns).map_err(temporal_error)?;
    new_instant(vm, &instant)
}

fn instant_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let one = to_temporal_instant(vm, host, arg(args, 0))?;
    let two = to_temporal_instant(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(one.as_i128().cmp(&two.as_i128()) as i32))
}

fn get_epoch_milliseconds(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    Ok(Value::from_number(
        read_instant(vm, this)?.epoch_milliseconds() as f64,
    ))
}

fn get_epoch_nanoseconds(
    vm: &mut Vm,
    _h: &mut dyn HostHooks<Vm>,
    this: Value,
    _a: &[Value],
) -> R<Value> {
    let ns = read_instant(vm, this)?.as_i128();
    let big = crate::bigint::BigInt::from(ns);
    Ok(Value::from_bigint(vm.heap.alloc_bigint(big)))
}

fn instant_add_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    subtract: bool,
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let duration = to_temporal_duration(vm, host, arg(args, 0))?;
    let result = if subtract {
        instant.subtract(&duration)
    } else {
        instant.add(&duration)
    }
    .map_err(temporal_error)?;
    new_instant(vm, &result)
}

fn instant_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_add_impl(vm, host, this, args, false)
}

fn instant_subtract(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    instant_add_impl(vm, host, this, args, true)
}

fn instant_until(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let other = to_temporal_instant(vm, host, arg(args, 0))?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = instant.until(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn instant_since(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let other = to_temporal_instant(vm, host, arg(args, 0))?;
    let options = options_object(vm, host, arg(args, 1))?;
    let settings = difference_settings(vm, host, options)?;
    let result = instant.since(&other, settings).map_err(temporal_error)?;
    new_duration(vm, &result)
}

fn instant_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let argument = arg(args, 0);
    if argument.is_undefined() {
        return Err(err(ErrorKind::TypeError, "roundTo is required"));
    }
    let options = shorthand_object(vm, host, argument, "smallestUnit")?;
    let rounding = rounding_options(vm, host, options)?;
    let result = instant.round(rounding).map_err(temporal_error)?;
    new_instant(vm, &result)
}

fn instant_equals(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let other = to_temporal_instant(vm, host, arg(args, 0))?;
    Ok(bool_value(instant.as_i128() == other.as_i128()))
}

fn instant_to_zoned_date_time_iso(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let time_zone = to_time_zone_identifier(vm, host, arg(args, 0))?;
    let result = instant
        .to_zoned_date_time_iso(time_zone)
        .map_err(temporal_error)?;
    new_zoned(vm, &result)
}

fn instant_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let options = options_object(vm, host, arg(args, 0))?;
    let precision = precision_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = precision_smallest_unit(vm, host, options)?;
    let time_zone_raw = property(vm, host, options, "timeZone")?;
    let time_zone = if time_zone_raw.is_undefined() {
        None
    } else {
        Some(to_time_zone_identifier(vm, host, time_zone_raw)?)
    };
    let string = instant
        .to_ixdtf_string(
            time_zone,
            to_string_options(precision, smallest_unit, rounding_mode),
        )
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

fn instant_to_json(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let instant = read_instant(vm, this)?;
    let string = instant
        .to_ixdtf_string(None, Default::default())
        .map_err(temporal_error)?;
    Ok(text_value(vm, &string))
}

fn instant_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    instant_to_json(vm, host, this, args)
}

pub(crate) fn install(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    install_type(
        vm,
        temporal,
        ("Instant", instant_ctor, 1),
        &[
            ("from", instant_from, 1),
            ("fromEpochMilliseconds", instant_from_epoch_milliseconds, 1),
            ("fromEpochNanoseconds", instant_from_epoch_nanoseconds, 1),
            ("compare", instant_compare, 2),
        ],
        &[
            ("add", instant_add, 1),
            ("subtract", instant_subtract, 1),
            ("until", instant_until, 1),
            ("since", instant_since, 1),
            ("round", instant_round, 1),
            ("equals", instant_equals, 1),
            ("toZonedDateTimeISO", instant_to_zoned_date_time_iso, 1),
            ("toString", instant_to_string, 0),
            ("toLocaleString", instant_to_locale_string, 0),
            ("toJSON", instant_to_json, 0),
            ("valueOf", value_of, 0),
        ],
        &[
            ("epochMilliseconds", get_epoch_milliseconds),
            ("epochNanoseconds", get_epoch_nanoseconds),
        ],
    );
    vm.exit_roots(base);
}
