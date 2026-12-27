// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Option parsing helpers shared by Temporal builtins.

use core::str::FromStr;

use temporal_rs::options::{
    DifferenceSettings, DisplayCalendar, DisplayOffset, DisplayTimeZone, Overflow,
    RoundingIncrement, RoundingMode, RoundingOptions, ToStringRoundingOptions, Unit,
};
use temporal_rs::parsers::Precision;

use crate::builtins::{R, err, fresh_object, sval, to_num, to_text};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, get_property};

use super::error::temporal_error;

/// Reads a property from an options object, returning `undefined` when absent.
#[optimize(size)]
pub(crate) fn property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
    name: &str,
) -> R<Value> {
    let Some(options) = options else {
        return Ok(Value::UNDEFINED);
    };
    let atom = vm.atoms.intern(name);
    get_property(vm, host, options, atom)
}

/// Implements `GetOptionsObject`: `undefined` maps to no options and anything
/// other than an object throws a TypeError.
#[optimize(size)]
pub(crate) fn options_object(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Option<Value>> {
    if value.is_undefined() {
        return Ok(None);
    }
    if value.is_object() {
        return Ok(Some(value));
    }
    Err(err(ErrorKind::TypeError, "options must be an object"))
}

/// Converts a string-valued option (shorthand) into a one-property object.
#[optimize(size)]
pub(crate) fn shorthand_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    key: &str,
) -> R<Option<Value>> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let base = vm.enter_roots();
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            None,
        );
        let object = Value::from_object(id);
        vm.root_temp(object);
        let text_value = sval(vm, &text);
        vm.root_temp(text_value);
        let atom = vm.atoms.intern(key);
        let _ = crate::builtins::object::define_data(
            vm,
            id,
            atom,
            text_value,
            PropertyFlags::WRITABLE
                .union(PropertyFlags::ENUMERABLE)
                .union(PropertyFlags::CONFIGURABLE),
        );
        vm.exit_roots(base);
        return Ok(Some(object));
    }
    options_object(vm, host, value)
}

fn parse_option<T: FromStr>(text: &str, message: &str) -> R<T> {
    T::from_str(text).map_err(|_| err(ErrorKind::RangeError, message))
}

/// Reads a string-valued option and parses it as `T`, returning `None` when absent.
#[optimize(size)]
pub(crate) fn enum_option<T: FromStr>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
    name: &str,
    message: &str,
) -> R<Option<T>> {
    let value = property(vm, host, options, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = to_text(vm, host, value)?;
    Ok(Some(parse_option(&text, message)?))
}

/// Reads an `overflow` option, defaulting to `constrain`.
#[optimize(size)]
pub(crate) fn overflow_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Overflow> {
    Ok(
        enum_option::<Overflow>(vm, host, options, "overflow", "invalid overflow option")?
            .unwrap_or(Overflow::Constrain),
    )
}

/// Reads a `roundingMode` option, returning `None` when absent.
#[optimize(size)]
pub(crate) fn rounding_mode_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<RoundingMode>> {
    enum_option::<RoundingMode>(
        vm,
        host,
        options,
        "roundingMode",
        "invalid roundingMode option",
    )
}

/// Reads a `roundingIncrement` option.
#[optimize(size)]
pub(crate) fn rounding_increment_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<RoundingIncrement>> {
    let value = property(vm, host, options, "roundingIncrement")?;
    if value.is_undefined() {
        return Ok(None);
    }
    let number = to_num(vm, host, value)?;
    RoundingIncrement::try_from(number)
        .map(Some)
        .map_err(temporal_error)
}

/// Reads a unit option, returning `None` when absent.
pub(crate) fn unit_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
    name: &str,
) -> R<Option<Unit>> {
    enum_option::<Unit>(vm, host, options, name, "invalid temporal unit")
}

/// Reads a `smallestUnit` option for toString-style precision.
pub(crate) fn precision_smallest_unit(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<Unit>> {
    unit_option(vm, host, options, "smallestUnit")
}

/// Reads the `fractionalSecondDigits` option.
#[optimize(size)]
pub(crate) fn precision_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Precision> {
    let value = property(vm, host, options, "fractionalSecondDigits")?;
    if value.is_undefined() {
        return Ok(Precision::Auto);
    }
    if value.is_number() {
        let number = to_num(vm, host, value)?;
        if !number.is_finite() {
            return Err(err(
                ErrorKind::RangeError,
                "fractionalSecondDigits must be finite",
            ));
        }
        let digits = number.floor();
        if !(0.0..=9.0).contains(&digits) {
            return Err(err(
                ErrorKind::RangeError,
                "fractionalSecondDigits must be between 0 and 9",
            ));
        }
        return Ok(Precision::Digit(digits as u8));
    }
    let text = to_text(vm, host, value)?;
    if text != "auto" {
        return Err(err(
            ErrorKind::RangeError,
            "fractionalSecondDigits must be auto or a number",
        ));
    }
    Ok(Precision::Auto)
}

/// Reads the `calendarName` option.
#[optimize(size)]
pub(crate) fn calendar_name_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<DisplayCalendar>> {
    enum_option::<DisplayCalendar>(
        vm,
        host,
        options,
        "calendarName",
        "invalid calendarName option",
    )
}

/// Reads the `offset` display option.
pub(crate) fn offset_display_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<DisplayOffset>> {
    enum_option::<DisplayOffset>(vm, host, options, "offset", "invalid offset display option")
}

/// Reads the `timeZoneName` display option.
#[optimize(size)]
pub(crate) fn time_zone_name_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<DisplayTimeZone>> {
    enum_option::<DisplayTimeZone>(
        vm,
        host,
        options,
        "timeZoneName",
        "invalid timeZoneName option",
    )
}

/// Builds `ToStringRoundingOptions` once the caller has read options in order.
#[optimize(size)]
pub(crate) fn to_string_options(
    precision: Precision,
    smallest_unit: Option<Unit>,
    rounding_mode: Option<RoundingMode>,
) -> ToStringRoundingOptions {
    ToStringRoundingOptions {
        precision,
        smallest_unit,
        rounding_mode,
    }
}

/// Reads the standard difference-settings options in alphabetical order.
#[optimize(size)]
pub(crate) fn difference_settings(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<DifferenceSettings> {
    let largest_unit = unit_option(vm, host, options, "largestUnit")?;
    let increment = rounding_increment_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = unit_option(vm, host, options, "smallestUnit")?;
    let mut settings = DifferenceSettings::default();
    settings.largest_unit = largest_unit;
    settings.smallest_unit = smallest_unit;
    settings.rounding_mode = rounding_mode;
    settings.increment = increment;
    Ok(settings)
}

/// Reads rounding options for `round` methods in spec order.
#[optimize(size)]
pub(crate) fn rounding_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<RoundingOptions> {
    let increment = rounding_increment_option(vm, host, options)?;
    let rounding_mode = rounding_mode_option(vm, host, options)?;
    let smallest_unit = unit_option(vm, host, options, "smallestUnit")?;
    if smallest_unit.is_none() {
        return Err(err(ErrorKind::RangeError, "smallestUnit is required"));
    }
    let mut options = RoundingOptions::default();
    options.largest_unit = Some(Unit::Auto);
    options.smallest_unit = smallest_unit;
    options.rounding_mode = rounding_mode;
    options.increment = increment;
    Ok(options)
}
