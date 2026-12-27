// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Serialized state and BigInt helpers for Temporal instances.

use core::str::FromStr;

use temporal_rs::{Calendar, Duration, Instant, TimeZone, ZonedDateTime};

use crate::builtins::{R, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

use super::error::temporal_error;
use super::{TAG_DURATION, TAG_INSTANT, TAG_ZONED, instance_state};

pub(crate) fn state_of(vm: &Vm, value: Value, tag: u32, name: &str) -> R<String> {
    instance_state(vm, value, tag)
        .ok_or_else(|| err(ErrorKind::TypeError, &format!("not a Temporal.{name}")))
}

/// Reads a duration from a `Temporal.Duration` receiver or value.
pub(crate) fn read_duration(vm: &Vm, value: Value) -> R<Duration> {
    let state = state_of(vm, value, TAG_DURATION, "Duration")?;
    decode_duration(&state)
}

/// Reads an instant from a `Temporal.Instant` receiver or value.
pub(crate) fn read_instant(vm: &Vm, value: Value) -> R<Instant> {
    let state = state_of(vm, value, TAG_INSTANT, "Instant")?;
    let ns = state
        .parse::<i128>()
        .map_err(|_| err(ErrorKind::TypeError, "invalid Temporal.Instant state"))?;
    Instant::try_new(ns).map_err(temporal_error)
}

/// Reads a zoned date-time from a `Temporal.ZonedDateTime` receiver or value.
pub(crate) fn read_zoned(vm: &Vm, value: Value) -> R<ZonedDateTime> {
    let state = state_of(vm, value, TAG_ZONED, "ZonedDateTime")?;
    decode_zoned(&state)
}

#[optimize(size)]
fn decode_duration(state: &str) -> R<Duration> {
    let parts: Vec<&str> = state.split(';').collect();
    if parts.len() != 10 {
        return Err(err(ErrorKind::TypeError, "invalid Temporal.Duration state"));
    }
    let get_i64 = |index: usize| -> R<i64> {
        parts[index]
            .parse::<i64>()
            .map_err(|_| err(ErrorKind::TypeError, "invalid Temporal.Duration state"))
    };
    let get_i128 = |index: usize| -> R<i128> {
        parts[index]
            .parse::<i128>()
            .map_err(|_| err(ErrorKind::TypeError, "invalid Temporal.Duration state"))
    };
    Duration::new(
        get_i64(0)?,
        get_i64(1)?,
        get_i64(2)?,
        get_i64(3)?,
        get_i64(4)?,
        get_i64(5)?,
        get_i64(6)?,
        get_i64(7)?,
        get_i128(8)?,
        get_i128(9)?,
    )
    .map_err(temporal_error)
}

/// Encodes a duration into the internal state string.
#[optimize(size)]
pub(crate) fn duration_state(duration: &Duration) -> String {
    format!(
        "{};{};{};{};{};{};{};{};{};{}",
        duration.years(),
        duration.months(),
        duration.weeks(),
        duration.days(),
        duration.hours(),
        duration.minutes(),
        duration.seconds(),
        duration.milliseconds(),
        duration.microseconds(),
        duration.nanoseconds(),
    )
}

#[optimize(size)]
fn decode_zoned(state: &str) -> R<ZonedDateTime> {
    let mut parts = state.split('\t');
    let ns = parts
        .next()
        .and_then(|part| part.parse::<i128>().ok())
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid Temporal.ZonedDateTime state"))?;
    let tz = parts
        .next()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid Temporal.ZonedDateTime state"))?;
    let cal = parts
        .next()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid Temporal.ZonedDateTime state"))?;
    let time_zone = TimeZone::try_from_identifier_str(tz).map_err(temporal_error)?;
    let calendar = Calendar::from_str(cal).map_err(temporal_error)?;
    ZonedDateTime::try_new(ns, time_zone, calendar).map_err(temporal_error)
}

/// Encodes a zoned date-time into its internal state string.
pub(crate) fn zoned_state(zdt: &ZonedDateTime) -> R<String> {
    let tz = zdt.time_zone().identifier().map_err(temporal_error)?;
    Ok(format!(
        "{}\t{}\t{}",
        zdt.epoch_nanoseconds().as_i128(),
        tz,
        zdt.calendar().identifier(),
    ))
}

/// Converts a JavaScript BigInt value into a Rust `BigInt`.
#[optimize(size)]
pub(crate) fn to_bigint(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    message: &str,
) -> R<crate::bigint::BigInt> {
    if let Some(id) = value.as_bigint() {
        return vm
            .heap
            .bigint(id)
            .cloned()
            .ok_or_else(|| err(ErrorKind::TypeError, message));
    }
    if let Some(flag) = value.as_bool() {
        return Ok(crate::bigint::BigInt::from(if flag { 1 } else { 0 }));
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return crate::builtins::bigint_ops::from_str_ecma(&text)
            .ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"));
    }
    if value.is_object() {
        let atom = vm.atoms.intern("valueOf");
        let method = crate::vm::get_property(vm, host, value, atom)?;
        if crate::builtins::object::is_callable(vm, method) {
            let result = vm.call_value(method, value, &[], host)?;
            if !result.is_object() {
                return to_bigint(vm, host, result, message);
            }
        }
        let atom = vm.atoms.intern("toString");
        let method = crate::vm::get_property(vm, host, value, atom)?;
        if crate::builtins::object::is_callable(vm, method) {
            let result = vm.call_value(method, value, &[], host)?;
            if !result.is_object() {
                return to_bigint(vm, host, result, message);
            }
        }
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert object to primitive value",
        ));
    }
    Err(err(ErrorKind::TypeError, message))
}

#[optimize(size)]
fn bigint_to_i128(big: &crate::bigint::BigInt) -> Option<i128> {
    use crate::bigint::Sign;
    let (sign, digits) = big.to_u64_digits();
    if digits.len() > 2 {
        return None;
    }
    let low = u128::from(digits.first().copied().unwrap_or(0));
    let high = u128::from(digits.get(1).copied().unwrap_or(0));
    let magnitude = low | (high << 64);
    match sign {
        Sign::Minus => Some((magnitude as i128).wrapping_neg()),
        Sign::Plus => i128::try_from(magnitude).ok(),
        Sign::Zero => Some(0),
    }
}

/// Converts a JavaScript value using `ToBigInt` and then to `i128`.
pub(crate) fn bigint_arg_i128(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    message: &str,
) -> R<i128> {
    let big = to_bigint(vm, host, value, message)?;
    bigint_to_i128(&big).ok_or_else(|| err(ErrorKind::RangeError, "BigInt value is out of range"))
}
