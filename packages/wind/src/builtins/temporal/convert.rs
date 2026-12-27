// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Conversions between JavaScript values and `temporal_rs` values.

use core::str::FromStr;

use temporal_rs::fields::{CalendarFields, DateTimeFields, ZonedDateTimeFields};
use temporal_rs::options::{
    Disambiguation, DisplayCalendar, OffsetDisambiguation, Overflow, RelativeTo,
    ToStringRoundingOptions,
};
use temporal_rs::parsed_intermediates::ParsedZonedDateTime;
use temporal_rs::partial::{
    PartialDate, PartialDateTime, PartialDuration, PartialYearMonth, PartialZonedDateTime,
};
use temporal_rs::{
    Calendar, Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, TimeZone, TinyAsciiStr, ZonedDateTime,
};

use crate::builtins::{R, err, to_num};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

use super::calendar::{
    check_time_overflow, get_calendar_slot_value_with_default, read_date_field_values,
    read_datetime_field_values, read_time_field_values, read_year_month_field_values,
    read_zoned_field_values, to_primitive_string,
};
use super::error::temporal_error;
use super::options::{enum_option, options_object, overflow_option, property};
use super::{
    TAG_DATE, TAG_DATETIME, TAG_DURATION, TAG_INSTANT, TAG_MONTH_DAY, TAG_TIME, TAG_YEAR_MONTH,
    TAG_ZONED, make_temporal, value_tag,
};
pub(crate) use super::state::{
    bigint_arg_i128, duration_state, read_duration, read_instant, read_zoned, state_of, zoned_state,
};

/// Implements `ToIntegerWithTruncation` and returns the truncated finite value.
pub(crate) fn finite_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    let number = to_num(vm, host, value)?;
    if !number.is_finite() {
        return Err(err(ErrorKind::RangeError, "value must be finite"));
    }
    Ok(number)
}

/// Reads a date from a `Temporal.PlainDate` receiver or value.
pub(crate) fn read_date(vm: &Vm, value: Value) -> R<PlainDate> {
    let state = state_of(vm, value, TAG_DATE, "PlainDate")?;
    PlainDate::from_utf8(state.as_bytes()).map_err(temporal_error)
}

/// Reads a time from a `Temporal.PlainTime` receiver or value.
pub(crate) fn read_time(vm: &Vm, value: Value) -> R<PlainTime> {
    let state = state_of(vm, value, TAG_TIME, "PlainTime")?;
    PlainTime::from_utf8(state.as_bytes()).map_err(temporal_error)
}

/// Reads a date-time from a `Temporal.PlainDateTime` receiver or value.
pub(crate) fn read_datetime(vm: &Vm, value: Value) -> R<PlainDateTime> {
    let state = state_of(vm, value, TAG_DATETIME, "PlainDateTime")?;
    PlainDateTime::from_utf8(state.as_bytes()).map_err(temporal_error)
}

#[optimize(size)]
fn parse_date_state(state: &str) -> R<(i32, u8, u8, Calendar)> {
    let annotation = state
        .find("[u-ca=")
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid calendar state"))?;
    let date_part = &state[..annotation];
    let cal_part = &state[annotation + 6..];
    let cal_text = cal_part
        .strip_suffix(']')
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid calendar state"))?;
    let mut rest = date_part;
    let sign = if let Some(trimmed) = rest.strip_prefix('-') {
        rest = trimmed;
        -1
    } else if let Some(trimmed) = rest.strip_prefix('+') {
        rest = trimmed;
        1
    } else {
        1
    };
    let mut parts = rest.split('-');
    let year_text = parts
        .next()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid date state"))?;
    let month_text = parts
        .next()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid date state"))?;
    let day_text = parts
        .next()
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid date state"))?;
    let year = year_text
        .parse::<i32>()
        .map_err(|_| err(ErrorKind::TypeError, "invalid date state"))?
        * sign;
    let month = month_text
        .parse::<u8>()
        .map_err(|_| err(ErrorKind::TypeError, "invalid date state"))?;
    let day = day_text
        .parse::<u8>()
        .map_err(|_| err(ErrorKind::TypeError, "invalid date state"))?;
    let calendar = Calendar::from_str(cal_text).map_err(temporal_error)?;
    Ok((year, month, day, calendar))
}

/// Reads a year-month from a `Temporal.PlainYearMonth` receiver or value.
pub(crate) fn read_year_month(vm: &Vm, value: Value) -> R<PlainYearMonth> {
    let state = state_of(vm, value, TAG_YEAR_MONTH, "PlainYearMonth")?;
    let (year, month, day, calendar) = parse_date_state(&state)?;
    PlainYearMonth::new_with_overflow(year, month, Some(day), calendar, Overflow::Reject)
        .map_err(temporal_error)
}

/// Reads a month-day from a `Temporal.PlainMonthDay` receiver or value.
pub(crate) fn read_month_day(vm: &Vm, value: Value) -> R<PlainMonthDay> {
    let state = state_of(vm, value, TAG_MONTH_DAY, "PlainMonthDay")?;
    let (year, month, day, calendar) = parse_date_state(&state)?;
    PlainMonthDay::new_with_overflow(month, day, calendar, Overflow::Reject, Some(year))
        .map_err(temporal_error)
}

/// Wraps a `PlainDate` into a JavaScript object.
pub(crate) fn new_date(vm: &mut Vm, date: &PlainDate) -> R<Value> {
    let state = date.to_ixdtf_string(DisplayCalendar::Auto);
    make_temporal(vm, "PlainDate", TAG_DATE, &state)
}

/// Wraps a `PlainTime` into a JavaScript object.
pub(crate) fn new_time(vm: &mut Vm, time: &PlainTime) -> R<Value> {
    let state = time
        .to_ixdtf_string(ToStringRoundingOptions::default())
        .map_err(temporal_error)?;
    make_temporal(vm, "PlainTime", TAG_TIME, &state)
}

/// Wraps a `PlainDateTime` into a JavaScript object.
pub(crate) fn new_datetime(vm: &mut Vm, datetime: &PlainDateTime) -> R<Value> {
    let state = datetime
        .to_ixdtf_string(ToStringRoundingOptions::default(), DisplayCalendar::Auto)
        .map_err(temporal_error)?;
    make_temporal(vm, "PlainDateTime", TAG_DATETIME, &state)
}

/// Wraps a `PlainYearMonth` into a JavaScript object.
pub(crate) fn new_year_month(vm: &mut Vm, year_month: &PlainYearMonth) -> R<Value> {
    let state = year_month.to_ixdtf_string(DisplayCalendar::Always);
    make_temporal(vm, "PlainYearMonth", TAG_YEAR_MONTH, &state)
}

/// Wraps a `PlainMonthDay` into a JavaScript object.
pub(crate) fn new_month_day(vm: &mut Vm, month_day: &PlainMonthDay) -> R<Value> {
    let state = month_day.to_ixdtf_string(DisplayCalendar::Always);
    make_temporal(vm, "PlainMonthDay", TAG_MONTH_DAY, &state)
}

/// Wraps a `Duration` into a JavaScript object.
pub(crate) fn new_duration(vm: &mut Vm, duration: &Duration) -> R<Value> {
    make_temporal(vm, "Duration", TAG_DURATION, &duration_state(duration))
}

/// Wraps an `Instant` into a JavaScript object.
pub(crate) fn new_instant(vm: &mut Vm, instant: &Instant) -> R<Value> {
    make_temporal(vm, "Instant", TAG_INSTANT, &instant.as_i128().to_string())
}

/// Wraps a `ZonedDateTime` into a JavaScript object.
pub(crate) fn new_zoned(vm: &mut Vm, zdt: &ZonedDateTime) -> R<Value> {
    let state = zoned_state(zdt)?;
    make_temporal(vm, "ZonedDateTime", TAG_ZONED, &state)
}

/// Parses a constructor time zone argument as an identifier or offset only.
#[optimize(size)]
pub(crate) fn constructor_time_zone(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<TimeZone> {
    if value.is_object() && value_tag(vm, value) == Some(TAG_ZONED) {
        return Ok(*read_zoned(vm, value)?.time_zone());
    }
    let Some(id) = value.as_string() else {
        return Err(err(
            ErrorKind::TypeError,
            "timeZone must be a string or Temporal.ZonedDateTime",
        ));
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    TimeZone::try_from_identifier_str(&text).map_err(temporal_error)
}

/// Implements `ToTemporalTimeZoneIdentifier`.
#[optimize(size)]
pub(crate) fn to_time_zone_identifier(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<TimeZone> {
    if value.is_object() && value_tag(vm, value) == Some(TAG_ZONED) {
        return Ok(*read_zoned(vm, value)?.time_zone());
    }
    let Some(id) = value.as_string() else {
        return Err(err(
            ErrorKind::TypeError,
            "timeZone must be a string or Temporal.ZonedDateTime",
        ));
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    TimeZone::try_from_str(&text).map_err(temporal_error)
}

fn read_overflow_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Overflow> {
    let options = options_object(vm, host, options.unwrap_or(Value::UNDEFINED))?;
    overflow_option(vm, host, options)
}

/// Implements `ToTemporalDate`.
#[optimize(size)]
pub(crate) fn to_temporal_date(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<PlainDate> {
    let options = options.unwrap_or(Value::UNDEFINED);
    if item.is_object() {
        match value_tag(vm, item) {
            Some(TAG_DATE) => {
                let date = read_date(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(date);
            }
            Some(TAG_ZONED) => {
                let zdt = read_zoned(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(zdt.to_plain_date());
            }
            Some(TAG_DATETIME) => {
                let dt = read_datetime(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(dt.to_plain_date());
            }
            _ => {}
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, item)?;
        let fields = read_date_field_values(vm, host, item, &calendar)?;
        let opts = options_object(vm, host, options)?;
        let overflow = overflow_option(vm, host, opts)?;
        PlainDate::from_partial(
            PartialDate {
                calendar_fields: fields,
                calendar,
            },
            Some(overflow),
        )
        .map_err(temporal_error)
    } else if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let date = PlainDate::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let _ = read_overflow_options(vm, host, Some(options))?;
        Ok(date)
    } else {
        Err(err(
            ErrorKind::TypeError,
            "ToTemporalDate item must be an object or string",
        ))
    }
}

/// Implements `ToTemporalDateTime`.
#[optimize(size)]
pub(crate) fn to_temporal_datetime(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<PlainDateTime> {
    let options = options.unwrap_or(Value::UNDEFINED);
    if item.is_object() {
        match value_tag(vm, item) {
            Some(TAG_DATETIME) => {
                let dt = read_datetime(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(dt);
            }
            Some(TAG_DATE) => {
                let date = read_date(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return date.to_plain_date_time(None).map_err(temporal_error);
            }
            Some(TAG_ZONED) => {
                let zdt = read_zoned(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(zdt.to_plain_date_time());
            }
            _ => {}
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, item)?;
        let (fields, time, negative) = read_datetime_field_values(vm, host, item, &calendar)?;
        let opts = options_object(vm, host, options)?;
        let overflow = overflow_option(vm, host, opts)?;
        check_time_overflow(negative, overflow)?;
        PlainDateTime::from_partial(
            PartialDateTime {
                fields: DateTimeFields {
                    calendar_fields: fields,
                    time,
                },
                calendar,
            },
            Some(overflow),
        )
        .map_err(temporal_error)
    } else if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let dt = PlainDateTime::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let _ = read_overflow_options(vm, host, Some(options))?;
        Ok(dt)
    } else {
        Err(err(
            ErrorKind::TypeError,
            "ToTemporalDateTime item must be an object or string",
        ))
    }
}

/// Implements `ToTemporalTime`.
#[optimize(size)]
pub(crate) fn to_temporal_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<PlainTime> {
    let options = options.unwrap_or(Value::UNDEFINED);
    if item.is_object() {
        match value_tag(vm, item) {
            Some(TAG_TIME) => {
                let time = read_time(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(time);
            }
            Some(TAG_DATETIME) => {
                let dt = read_datetime(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(dt.to_plain_time());
            }
            Some(TAG_ZONED) => {
                let zdt = read_zoned(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(zdt.to_plain_time());
            }
            _ => {}
        }
        let (time, negative) = read_time_field_values(vm, host, item)?;
        let opts = options_object(vm, host, options)?;
        let overflow = overflow_option(vm, host, opts)?;
        check_time_overflow(negative, overflow)?;
        PlainTime::from_partial(time, Some(overflow)).map_err(temporal_error)
    } else if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let time = PlainTime::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let _ = read_overflow_options(vm, host, Some(options))?;
        Ok(time)
    } else {
        Err(err(
            ErrorKind::TypeError,
            "ToTemporalTime item must be an object or string",
        ))
    }
}

/// Implements `ToTemporalYearMonth`.
#[optimize(size)]
pub(crate) fn to_temporal_year_month(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<PlainYearMonth> {
    let options = options.unwrap_or(Value::UNDEFINED);
    if item.is_object() {
        match value_tag(vm, item) {
            Some(TAG_YEAR_MONTH) => {
                let ym = read_year_month(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(ym);
            }
            Some(TAG_DATE) => {
                let date = read_date(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return date.to_plain_year_month().map_err(temporal_error);
            }
            Some(TAG_DATETIME) => {
                let dt = read_datetime(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return dt
                    .to_plain_date()
                    .to_plain_year_month()
                    .map_err(temporal_error);
            }
            _ => {}
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, item)?;
        let fields = read_year_month_field_values(vm, host, item, &calendar)?;
        let opts = options_object(vm, host, options)?;
        let overflow = overflow_option(vm, host, opts)?;
        PlainYearMonth::from_partial(
            PartialYearMonth {
                calendar_fields: fields,
                calendar,
            },
            Some(overflow),
        )
        .map_err(temporal_error)
    } else if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let ym = PlainYearMonth::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let _ = read_overflow_options(vm, host, Some(options))?;
        Ok(ym)
    } else {
        Err(err(
            ErrorKind::TypeError,
            "ToTemporalYearMonth item must be an object or string",
        ))
    }
}

#[optimize(size)]
fn month_day_fields_from_date(date: &PlainDate) -> CalendarFields {
    let mut fields = CalendarFields::new();
    fields.year = Some(date.year());
    fields.month = Some(date.month());
    fields.month_code = Some(date.month_code());
    fields.day = Some(date.day());
    fields.era = date
        .era()
        .and_then(|era| TinyAsciiStr::<19>::try_from_str(era.as_str()).ok());
    fields.era_year = date.era_year();
    fields
}

fn month_day_from_date(date: &PlainDate, overflow: Overflow) -> R<PlainMonthDay> {
    let partial = PartialDate {
        calendar_fields: month_day_fields_from_date(date),
        calendar: date.calendar().clone(),
    };
    PlainMonthDay::from_partial(partial, Some(overflow)).map_err(temporal_error)
}

/// Implements `ToTemporalMonthDay`.
#[optimize(size)]
pub(crate) fn to_temporal_month_day(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<PlainMonthDay> {
    let options = options.unwrap_or(Value::UNDEFINED);
    if item.is_object() {
        match value_tag(vm, item) {
            Some(TAG_MONTH_DAY) => {
                let md = read_month_day(vm, item)?;
                let _ = read_overflow_options(vm, host, Some(options))?;
                return Ok(md);
            }
            Some(TAG_DATE) => {
                let date = read_date(vm, item)?;
                let overflow = read_overflow_options(vm, host, Some(options))?;
                return month_day_from_date(&date, overflow);
            }
            Some(TAG_DATETIME) => {
                let dt = read_datetime(vm, item)?;
                let overflow = read_overflow_options(vm, host, Some(options))?;
                return month_day_from_date(&dt.to_plain_date(), overflow);
            }
            _ => {}
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, item)?;
        let fields = read_date_field_values(vm, host, item, &calendar)?;
        let opts = options_object(vm, host, options)?;
        let overflow = overflow_option(vm, host, opts)?;
        PlainMonthDay::from_partial(
            PartialDate {
                calendar_fields: fields,
                calendar,
            },
            Some(overflow),
        )
        .map_err(temporal_error)
    } else if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let md = PlainMonthDay::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let _ = read_overflow_options(vm, host, Some(options))?;
        Ok(md)
    } else {
        Err(err(
            ErrorKind::TypeError,
            "ToTemporalMonthDay item must be an object or string",
        ))
    }
}

/// Reads a partial duration record in alphabetical field order.
#[optimize(size)]
pub(crate) fn to_partial_duration(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<PartialDuration> {
    if !value.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "temporalDurationLike must be an object",
        ));
    }
    let mut partial = PartialDuration::empty();
    for name in [
        "days",
        "hours",
        "microseconds",
        "milliseconds",
        "minutes",
        "months",
        "nanoseconds",
        "seconds",
        "weeks",
        "years",
    ] {
        let raw = property(vm, host, Some(value), name)?;
        if raw.is_undefined() {
            continue;
        }
        let number = finite_f64(vm, host, raw)?;
        let integral = |v: f64| -> R<i64> {
            if v.fract() != 0.0 || v < i64::MIN as f64 || v > i64::MAX as f64 {
                Err(err(
                    ErrorKind::RangeError,
                    "duration field must be an integer",
                ))
            } else {
                Ok(v as i64)
            }
        };
        let integral128 = |v: f64| -> R<i128> {
            if v.fract() != 0.0 || v < i128::MIN as f64 || v > i128::MAX as f64 {
                Err(err(
                    ErrorKind::RangeError,
                    "duration field must be an integer",
                ))
            } else {
                Ok(v as i128)
            }
        };
        match name {
            "days" => partial.days = Some(integral(number)?),
            "hours" => partial.hours = Some(integral(number)?),
            "microseconds" => partial.microseconds = Some(integral128(number)?),
            "milliseconds" => partial.milliseconds = Some(integral(number)?),
            "minutes" => partial.minutes = Some(integral(number)?),
            "months" => partial.months = Some(integral(number)?),
            "nanoseconds" => partial.nanoseconds = Some(integral128(number)?),
            "seconds" => partial.seconds = Some(integral(number)?),
            "weeks" => partial.weeks = Some(integral(number)?),
            _ => partial.years = Some(integral(number)?),
        }
    }
    Ok(partial)
}

/// Implements `ToTemporalDuration`.
#[optimize(size)]
pub(crate) fn to_temporal_duration(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Duration> {
    if value.is_object() && value_tag(vm, value) == Some(TAG_DURATION) {
        return read_duration(vm, value);
    }
    if value.is_object() {
        let partial = to_partial_duration(vm, host, value)?;
        return Duration::from_partial_duration(partial).map_err(temporal_error);
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Duration::from_utf8(text.as_bytes()).map_err(temporal_error);
    }
    Err(err(
        ErrorKind::TypeError,
        "invalid Temporal.Duration-like value",
    ))
}

/// Implements `ToTemporalInstant`.
#[optimize(size)]
pub(crate) fn to_temporal_instant(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Instant> {
    if value.is_object() {
        match value_tag(vm, value) {
            Some(TAG_INSTANT) => return read_instant(vm, value),
            Some(TAG_ZONED) => return Ok(read_zoned(vm, value)?.to_instant()),
            _ => {}
        }
    }
    let text = to_primitive_string(vm, host, value)?;
    Instant::from_utf8(text.as_bytes()).map_err(temporal_error)
}

#[optimize(size)]
fn parse_zoned_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
    default_offset: OffsetDisambiguation,
) -> R<(Disambiguation, OffsetDisambiguation, Overflow)> {
    let options = options_object(vm, host, options.unwrap_or(Value::UNDEFINED))?;
    let disambiguation = enum_option::<Disambiguation>(
        vm,
        host,
        options,
        "disambiguation",
        "invalid disambiguation option",
    )?
    .unwrap_or(Disambiguation::Compatible);
    let offset =
        enum_option::<OffsetDisambiguation>(vm, host, options, "offset", "invalid offset option")?
            .unwrap_or(default_offset);
    let overflow = overflow_option(vm, host, options)?;
    Ok((disambiguation, offset, overflow))
}

/// Reads disambiguation, offset, and overflow options in spec order.
pub(crate) fn zoned_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<(Disambiguation, OffsetDisambiguation, Overflow)> {
    parse_zoned_options(vm, host, options, OffsetDisambiguation::Reject)
}

/// Reads `ZonedDateTime.prototype.with` options, whose offset default is prefer.
pub(crate) fn zoned_with_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<(Disambiguation, OffsetDisambiguation, Overflow)> {
    parse_zoned_options(vm, host, options, OffsetDisambiguation::Prefer)
}

/// Implements `ToTemporalZonedDateTime`.
#[optimize(size)]
pub(crate) fn to_temporal_zoned(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    options: Option<Value>,
) -> R<ZonedDateTime> {
    if item.is_object() {
        if value_tag(vm, item) == Some(TAG_ZONED) {
            let zdt = read_zoned(vm, item)?;
            let _ = zoned_options(vm, host, options)?;
            return Ok(zdt);
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, item)?;
        let values = read_zoned_field_values(vm, host, item, &calendar)?;
        if values.time_zone.is_undefined() {
            return Err(err(
                ErrorKind::TypeError,
                "timeZone is required to convert to Temporal.ZonedDateTime",
            ));
        }
        let time_zone = to_time_zone_identifier(vm, host, values.time_zone)?;
        let (disambiguation, offset, overflow) = zoned_options(vm, host, options)?;
        check_time_overflow(values.negative, overflow)?;
        let partial = PartialZonedDateTime {
            fields: ZonedDateTimeFields {
                calendar_fields: values.fields,
                time: values.time,
                offset: values.offset,
            },
            timezone: Some(time_zone),
            calendar,
        };
        return ZonedDateTime::from_partial(
            partial,
            Some(overflow),
            Some(disambiguation),
            Some(offset),
        )
        .map_err(temporal_error);
    }
    if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let parsed = ParsedZonedDateTime::from_utf8(text.as_bytes()).map_err(temporal_error)?;
        let (disambiguation, offset, _overflow) = zoned_options(vm, host, options)?;
        return ZonedDateTime::from_parsed(parsed, disambiguation, offset).map_err(temporal_error);
    }
    Err(err(
        ErrorKind::TypeError,
        "Temporal.ZonedDateTime.from only accepts an object or string",
    ))
}

/// Implements `GetTemporalRelativeToOption`.
#[optimize(size)]
pub(crate) fn relative_to_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Option<RelativeTo>> {
    let value = property(vm, host, options, "relativeTo")?;
    if value.is_undefined() {
        return Ok(None);
    }
    if value.is_object() {
        match value_tag(vm, value) {
            Some(TAG_ZONED) => {
                return Ok(Some(RelativeTo::ZonedDateTime(read_zoned(vm, value)?)));
            }
            Some(TAG_DATE) => {
                return Ok(Some(RelativeTo::PlainDate(read_date(vm, value)?)));
            }
            Some(TAG_DATETIME) => {
                return Ok(Some(RelativeTo::PlainDate(
                    read_datetime(vm, value)?.to_plain_date(),
                )));
            }
            _ => {}
        }
        let calendar = get_calendar_slot_value_with_default(vm, host, value)?;
        let values = read_zoned_field_values(vm, host, value, &calendar)?;
        if values.time_zone.is_undefined() {
            let date = PlainDate::from_partial(
                PartialDate {
                    calendar_fields: values.fields,
                    calendar,
                },
                None,
            )
            .map_err(temporal_error)?;
            return Ok(Some(RelativeTo::PlainDate(date)));
        }
        let time_zone = to_time_zone_identifier(vm, host, values.time_zone)?;
        let partial = PartialZonedDateTime {
            fields: ZonedDateTimeFields {
                calendar_fields: values.fields,
                time: values.time,
                offset: values.offset,
            },
            timezone: Some(time_zone),
            calendar,
        };
        let zdt = ZonedDateTime::from_partial(partial, None, None, None).map_err(temporal_error)?;
        return Ok(Some(RelativeTo::ZonedDateTime(zdt)));
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let relative = RelativeTo::try_from_str(&text).map_err(temporal_error)?;
        return Ok(Some(relative));
    }
    Err(err(
        ErrorKind::TypeError,
        "relativeTo must be an object or string",
    ))
}

/// Reads the `overflow` option for callers that already parsed options.
pub(crate) fn overflow_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Option<Value>,
) -> R<Overflow> {
    let options = options_object(vm, host, options.unwrap_or(Value::UNDEFINED))?;
    overflow_option(vm, host, options)
}

/// Implements `IsPartialTemporalObject`, returning the input object.
#[optimize(size)]
pub(crate) fn partial_temporal_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Value> {
    if value_tag(vm, value).is_some() {
        return Err(err(
            ErrorKind::TypeError,
            "Temporal object is not a valid partial field bag",
        ));
    }
    let calendar = property(vm, host, Some(value), "calendar")?;
    if !calendar.is_undefined() {
        return Err(err(ErrorKind::TypeError, "calendar may not be set here"));
    }
    let time_zone = property(vm, host, Some(value), "timeZone")?;
    if !time_zone.is_undefined() {
        return Err(err(ErrorKind::TypeError, "timeZone may not be set here"));
    }
    Ok(value)
}
