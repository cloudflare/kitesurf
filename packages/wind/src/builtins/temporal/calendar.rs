// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calendar identifier parsing and `PrepareCalendarFields` helpers.

use core::str::FromStr;

use temporal_rs::fields::{CalendarFields, YearMonthCalendarFields};
use temporal_rs::partial::PartialTime;
use temporal_rs::{Calendar, MonthCode, TinyAsciiStr, UtcOffset};

use crate::builtins::{R, err, to_num};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

use super::error::temporal_error;
use super::options::property;
use super::{TAG_DATE, TAG_DATETIME, TAG_MONTH_DAY, TAG_YEAR_MONTH, TAG_ZONED, value_tag};

/// Converts a JavaScript value into a `FiniteF64`-checked number.
fn finite(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    let number = to_num(vm, host, value)?;
    if !number.is_finite() {
        return Err(err(ErrorKind::RangeError, "value must be finite"));
    }
    Ok(number)
}

fn to_positive_u8(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u8> {
    let number = finite(vm, host, value)?;
    let truncated = number.trunc();
    let clamped = truncated.clamp(0.0, 255.0) as u8;
    if clamped == 0 {
        return Err(err(ErrorKind::RangeError, "value must be positive"));
    }
    Ok(clamped)
}

fn to_i32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<i32> {
    let number = finite(vm, host, value)?;
    Ok(number
        .trunc()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
}

fn to_time_component(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    max: u16,
) -> R<(u16, bool)> {
    let number = finite(vm, host, value)?;
    let negative = number < 0.0;
    Ok((number.trunc().clamp(0.0, f64::from(max)) as u16, negative))
}

/// Rejects a negative time field when overflow is `reject`.
pub(crate) fn check_time_overflow(
    negative: bool,
    overflow: temporal_rs::options::Overflow,
) -> R<()> {
    if negative && overflow == temporal_rs::options::Overflow::Reject {
        return Err(err(ErrorKind::RangeError, "negative time field"));
    }
    Ok(())
}

/// Converts a value to a primitive with string preference, requiring a string.
pub(crate) fn to_primitive_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<String> {
    if let Some(id) = value.as_string() {
        return Ok(vm.heap.strings.to_rust_string_lossy(id));
    }
    let primitive = if value.is_object() {
        let symbol_key =
            crate::atom::Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
        let exotic = crate::vm::get_property(vm, host, value, symbol_key)?;
        if !exotic.is_nullish() {
            if !crate::builtins::object::is_callable(vm, exotic) {
                return Err(err(
                    ErrorKind::TypeError,
                    &format!(
                        "{} is not a function",
                        crate::builtins::describe::call_site_text(vm, exotic)
                    ),
                ));
            }
            let hint = crate::builtins::sval(vm, "string");
            let result = vm.call_value(exotic, value, &[hint], host)?;
            if result.is_object() {
                return Err(err(
                    ErrorKind::TypeError,
                    "cannot convert object to primitive value",
                ));
            }
            result
        } else {
            let mut primitive = None;
            for name in ["toString", "valueOf"] {
                let atom = vm.atoms.intern(name);
                let method = crate::vm::get_property(vm, host, value, atom)?;
                if !crate::builtins::object::is_callable(vm, method) {
                    continue;
                }
                let result = vm.call_value(method, value, &[], host)?;
                if !result.is_object() {
                    primitive = Some(result);
                    break;
                }
            }
            primitive.ok_or_else(|| {
                err(
                    ErrorKind::TypeError,
                    "cannot convert object to primitive value",
                )
            })?
        }
    } else {
        value
    };
    let primitive = if primitive.is_object() {
        return Err(err(ErrorKind::TypeError, "expected a string"));
    } else {
        primitive
    };
    primitive
        .as_string()
        .map(|id| vm.heap.strings.to_rust_string_lossy(id))
        .ok_or_else(|| err(ErrorKind::TypeError, "expected a string"))
}

/// Rejects the Intl-only `islamic` fallback, which Temporal does not accept.
fn reject_intl_only_calendar(text: &str) -> R<()> {
    if text.eq_ignore_ascii_case("islamic") {
        return Err(err(
            ErrorKind::RangeError,
            "islamic calendar is only supported in Intl.DateTimeFormat",
        ));
    }
    Ok(())
}

/// Parses a calendar identifier string.
pub(crate) fn parse_calendar(text: &str) -> R<Calendar> {
    reject_intl_only_calendar(text)?;
    Calendar::from_str(text).map_err(temporal_error)
}

/// Converts a constructor calendar argument into a `Calendar`.
pub(crate) fn calendar_slot_value(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Calendar> {
    if value.is_undefined() {
        return Ok(Calendar::ISO);
    }
    if value.is_object()
        && let Some(calendar) = calendar_of_temporal(vm, value)
    {
        return calendar;
    }
    let Some(id) = value.as_string() else {
        return Err(err(ErrorKind::TypeError, "calendar must be a string"));
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    reject_intl_only_calendar(&text)?;
    Calendar::try_from_utf8(text.as_bytes()).map_err(temporal_error)
}

/// Implements `ToTemporalCalendarIdentifier`.
pub(crate) fn to_temporal_calendar_identifier(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Calendar> {
    if value.is_object() {
        if let Some(calendar) = calendar_of_temporal(vm, value) {
            return calendar;
        }
        return Err(err(ErrorKind::TypeError, "calendar must be a string"));
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return parse_calendar(&text);
    }
    Err(err(ErrorKind::TypeError, "calendar must be a string"))
}

/// Returns the calendar held by temporal instances that have one.
pub(crate) fn calendar_of_temporal(vm: &mut Vm, value: Value) -> Option<R<Calendar>> {
    let tag = value_tag(vm, value)?;
    match tag {
        TAG_DATE => Some(super::convert::read_date(vm, value).map(|date| date.calendar().clone())),
        TAG_DATETIME => {
            Some(super::convert::read_datetime(vm, value).map(|dt| dt.calendar().clone()))
        }
        TAG_YEAR_MONTH => {
            Some(super::convert::read_year_month(vm, value).map(|ym| ym.calendar().clone()))
        }
        TAG_MONTH_DAY => {
            Some(super::convert::read_month_day(vm, value).map(|md| md.calendar().clone()))
        }
        TAG_ZONED => Some(super::convert::read_zoned(vm, value).map(|zdt| zdt.calendar().clone())),
        _ => None,
    }
}

/// Implements `GetTemporalCalendarSlotValueWithISODefault`.
pub(crate) fn get_calendar_slot_value_with_default(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Calendar> {
    if object.is_object()
        && let Some(calendar) = calendar_of_temporal(vm, object)
    {
        return calendar;
    }
    let calendar_like = property(vm, host, Some(object), "calendar")?;
    if calendar_like.is_undefined() {
        return Ok(Calendar::ISO);
    }
    to_temporal_calendar_identifier(vm, host, calendar_like)
}

/// Whether the calendar exposes `era` and `eraYear` fields.
fn has_era_fields(calendar: &Calendar) -> bool {
    !matches!(calendar.identifier(), "iso8601" | "chinese" | "dangi")
}

fn read_u8_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    name: &str,
) -> R<Option<u8>> {
    let value = property(vm, host, Some(object), name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(to_positive_u8(vm, host, value)?))
}

fn read_i32_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    name: &str,
) -> R<Option<i32>> {
    let value = property(vm, host, Some(object), name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(to_i32(vm, host, value)?))
}

/// Reads a single optional `day` field value.
pub(crate) fn read_day_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Option<u8>> {
    let value = property(vm, host, Some(object), "day")?;
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(to_positive_u8(vm, host, value)?))
}

/// Reads a single optional `year` field value, falling back to `era`/`eraYear`.
pub(crate) fn read_year_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Option<i32>> {
    let value = property(vm, host, Some(object), "year")?;
    if !value.is_undefined() {
        return Ok(Some(to_i32(vm, host, value)?));
    }
    let era = property(vm, host, Some(object), "era")?;
    let era_year = property(vm, host, Some(object), "eraYear")?;
    if era_year.is_undefined() || era.is_undefined() {
        return Ok(None);
    }
    let year = to_i32(vm, host, era_year)?;
    let era_text = to_primitive_string(vm, host, era)?;
    let lower = era_text.to_ascii_lowercase();
    if matches!(lower.as_str(), "bc" | "bce") {
        let iso_year = 1i32
            .checked_sub(year)
            .ok_or_else(|| err(ErrorKind::RangeError, "year is out of range"))?;
        return Ok(Some(iso_year));
    }
    Ok(Some(year))
}

fn read_era(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Option<TinyAsciiStr<19>>> {
    let value = property(vm, host, Some(object), "era")?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = to_primitive_string(vm, host, value)?;
    TinyAsciiStr::<19>::try_from_str(&text)
        .map(Some)
        .map_err(|_| err(ErrorKind::RangeError, "invalid era"))
}

fn read_month_code(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Option<MonthCode>> {
    let value = property(vm, host, Some(object), "monthCode")?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = to_primitive_string(vm, host, value)?;
    MonthCode::from_str(&text).map(Some).map_err(temporal_error)
}

/// Reads date fields in `PrepareCalendarFields` order.
pub(crate) fn read_date_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    calendar: &Calendar,
) -> R<CalendarFields> {
    let mut fields = CalendarFields::new();
    fields.day = read_u8_field(vm, host, object, "day")?;
    if has_era_fields(calendar) {
        fields.era = read_era(vm, host, object)?;
        fields.era_year = read_i32_field(vm, host, object, "eraYear")?;
    }
    fields.month = read_u8_field(vm, host, object, "month")?;
    fields.month_code = read_month_code(vm, host, object)?;
    fields.year = read_i32_field(vm, host, object, "year")?;
    Ok(fields)
}

/// Reads year-month fields in `PrepareCalendarFields` order.
pub(crate) fn read_year_month_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    calendar: &Calendar,
) -> R<YearMonthCalendarFields> {
    let mut fields = YearMonthCalendarFields::new();
    if has_era_fields(calendar) {
        fields.era = read_era(vm, host, object)?;
        fields.era_year = read_i32_field(vm, host, object, "eraYear")?;
    }
    fields.month = read_u8_field(vm, host, object, "month")?;
    fields.month_code = read_month_code(vm, host, object)?;
    fields.year = read_i32_field(vm, host, object, "year")?;
    Ok(fields)
}

/// Reads the six time fields in alphabetical order, returning a negative flag.
pub(crate) fn read_time_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<(PartialTime, bool)> {
    let mut time = PartialTime::new();
    let mut negative = false;
    for name in [
        "hour",
        "microsecond",
        "millisecond",
        "minute",
        "nanosecond",
        "second",
    ] {
        let value = property(vm, host, Some(object), name)?;
        if value.is_undefined() {
            continue;
        }
        let (component, is_negative) = to_time_component(vm, host, value, 65535)?;
        negative |= is_negative;
        match name {
            "hour" => time.hour = Some(component as u8),
            "minute" => time.minute = Some(component as u8),
            "second" => time.second = Some(component as u8),
            "millisecond" => time.millisecond = Some(component),
            "microsecond" => time.microsecond = Some(component),
            _ => time.nanosecond = Some(component),
        }
    }
    Ok((time, negative))
}

/// Reads date and time fields in alphabetical order, returning a negative flag.
pub(crate) fn read_datetime_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    calendar: &Calendar,
) -> R<(CalendarFields, PartialTime, bool)> {
    let mut fields = CalendarFields::new();
    let mut time = PartialTime::new();
    let mut negative = false;
    let eras = has_era_fields(calendar);
    // Alphabetical: day, era, eraYear, hour, microsecond, millisecond,
    // minute, month, monthCode, nanosecond, second, year.
    fields.day = read_u8_field(vm, host, object, "day")?;
    if eras {
        fields.era = read_era(vm, host, object)?;
        fields.era_year = read_i32_field(vm, host, object, "eraYear")?;
    }
    read_time_field_value(vm, host, object, "hour", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "microsecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "millisecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "minute", &mut time, &mut negative)?;
    fields.month = read_u8_field(vm, host, object, "month")?;
    fields.month_code = read_month_code(vm, host, object)?;
    read_time_field_value(vm, host, object, "nanosecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "second", &mut time, &mut negative)?;
    fields.year = read_i32_field(vm, host, object, "year")?;
    Ok((fields, time, negative))
}

fn read_time_field_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    name: &str,
    time: &mut PartialTime,
    negative: &mut bool,
) -> R<()> {
    let value = property(vm, host, Some(object), name)?;
    if value.is_undefined() {
        return Ok(());
    }
    let (component, is_negative) = to_time_component(vm, host, value, 65535)?;
    *negative |= is_negative;
    match name {
        "hour" => time.hour = Some(component as u8),
        "minute" => time.minute = Some(component as u8),
        "second" => time.second = Some(component as u8),
        "millisecond" => time.millisecond = Some(component),
        "microsecond" => time.microsecond = Some(component),
        _ => time.nanosecond = Some(component),
    }
    Ok(())
}

/// Reads an optional `offset` field.
pub(crate) fn read_offset_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Option<UtcOffset>> {
    let value = property(vm, host, Some(object), "offset")?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = to_primitive_string(vm, host, value)?;
    UtcOffset::from_str(&text).map(Some).map_err(temporal_error)
}

/// Reads the `timeZone` field raw value.
pub(crate) fn read_time_zone_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
) -> R<Value> {
    property(vm, host, Some(object), "timeZone")
}

/// The full set of caller-side working values for zoned date-time field bags.
pub(crate) struct ZonedFieldValues {
    pub(crate) fields: CalendarFields,
    pub(crate) time: PartialTime,
    pub(crate) offset: Option<UtcOffset>,
    pub(crate) time_zone: Value,
    pub(crate) negative: bool,
}

/// Reads zoned date-time fields excluding `timeZone`.
pub(crate) fn read_zoned_local_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    calendar: &Calendar,
) -> R<(CalendarFields, PartialTime, Option<UtcOffset>, bool)> {
    let mut fields = CalendarFields::new();
    let mut time = PartialTime::new();
    let mut negative = false;
    let eras = has_era_fields(calendar);
    fields.day = read_u8_field(vm, host, object, "day")?;
    if eras {
        fields.era = read_era(vm, host, object)?;
        fields.era_year = read_i32_field(vm, host, object, "eraYear")?;
    }
    read_time_field_value(vm, host, object, "hour", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "microsecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "millisecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "minute", &mut time, &mut negative)?;
    fields.month = read_u8_field(vm, host, object, "month")?;
    fields.month_code = read_month_code(vm, host, object)?;
    read_time_field_value(vm, host, object, "nanosecond", &mut time, &mut negative)?;
    let offset = read_offset_field(vm, host, object)?;
    read_time_field_value(vm, host, object, "second", &mut time, &mut negative)?;
    fields.year = read_i32_field(vm, host, object, "year")?;
    Ok((fields, time, offset, negative))
}

/// Reads every zoned date-time field in alphabetical order.
pub(crate) fn read_zoned_field_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    calendar: &Calendar,
) -> R<ZonedFieldValues> {
    let mut fields = CalendarFields::new();
    let mut time = PartialTime::new();
    let mut negative = false;
    let eras = has_era_fields(calendar);
    // Alphabetical: day, era, eraYear, hour, microsecond, millisecond, minute,
    // month, monthCode, nanosecond, offset, second, timeZone, year.
    fields.day = read_u8_field(vm, host, object, "day")?;
    if eras {
        fields.era = read_era(vm, host, object)?;
        fields.era_year = read_i32_field(vm, host, object, "eraYear")?;
    }
    read_time_field_value(vm, host, object, "hour", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "microsecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "millisecond", &mut time, &mut negative)?;
    read_time_field_value(vm, host, object, "minute", &mut time, &mut negative)?;
    fields.month = read_u8_field(vm, host, object, "month")?;
    fields.month_code = read_month_code(vm, host, object)?;
    read_time_field_value(vm, host, object, "nanosecond", &mut time, &mut negative)?;
    let offset = read_offset_field(vm, host, object)?;
    read_time_field_value(vm, host, object, "second", &mut time, &mut negative)?;
    let time_zone = read_time_zone_field(vm, host, object)?;
    fields.year = read_i32_field(vm, host, object, "year")?;
    Ok(ZonedFieldValues {
        fields,
        time,
        offset,
        time_zone,
        negative,
    })
}
