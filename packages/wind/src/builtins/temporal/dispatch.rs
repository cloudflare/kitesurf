// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One magic-dispatched prototype getter shared by every Temporal type.
//! A magic value packs the instance tag in the high bits and the field id in
//! the low six bits, so all accessors share one native and one receiver check.

use alloc::format;

use temporal_rs::Sign;
use temporal_rs::{
    Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay, PlainTime, PlainYearMonth,
    ZonedDateTime,
};

use crate::builtins::{R, err};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

use super::convert::{
    read_date, read_datetime, read_duration, read_instant, read_month_day, read_time,
    read_year_month, read_zoned,
};
use super::error::temporal_error;
use super::plain::{bool_value, text_value};
use super::{
    TAG_DATE, TAG_DATETIME, TAG_DURATION, TAG_INSTANT, TAG_MONTH_DAY, TAG_TIME, TAG_YEAR_MONTH,
    TAG_ZONED,
};

const FIELD_YEAR: u16 = 0;
const FIELD_MONTH: u16 = 1;
const FIELD_MONTH_CODE: u16 = 2;
const FIELD_DAY: u16 = 3;
const FIELD_HOUR: u16 = 4;
const FIELD_MINUTE: u16 = 5;
const FIELD_SECOND: u16 = 6;
const FIELD_MILLISECOND: u16 = 7;
const FIELD_MICROSECOND: u16 = 8;
const FIELD_NANOSECOND: u16 = 9;
const FIELD_DAY_OF_WEEK: u16 = 10;
const FIELD_DAY_OF_YEAR: u16 = 11;
const FIELD_WEEK_OF_YEAR: u16 = 12;
const FIELD_YEAR_OF_WEEK: u16 = 13;
const FIELD_DAYS_IN_WEEK: u16 = 14;
const FIELD_DAYS_IN_MONTH: u16 = 15;
const FIELD_DAYS_IN_YEAR: u16 = 16;
const FIELD_MONTHS_IN_YEAR: u16 = 17;
const FIELD_IN_LEAP_YEAR: u16 = 18;
const FIELD_ERA: u16 = 19;
const FIELD_ERA_YEAR: u16 = 20;
const FIELD_CALENDAR_ID: u16 = 21;
const FIELD_TIME_ZONE_ID: u16 = 22;
const FIELD_OFFSET: u16 = 23;
const FIELD_OFFSET_NANOSECONDS: u16 = 24;
const FIELD_HOURS_IN_DAY: u16 = 25;
const FIELD_EPOCH_MILLISECONDS: u16 = 26;
const FIELD_EPOCH_NANOSECONDS: u16 = 27;
const FIELD_YEARS: u16 = 28;
const FIELD_MONTHS: u16 = 29;
const FIELD_WEEKS: u16 = 30;
const FIELD_DAYS: u16 = 31;
const FIELD_HOURS: u16 = 32;
const FIELD_MINUTES: u16 = 33;
const FIELD_SECONDS: u16 = 34;
const FIELD_MILLISECONDS: u16 = 35;
const FIELD_MICROSECONDS: u16 = 36;
const FIELD_NANOSECONDS: u16 = 37;
const FIELD_SIGN: u16 = 38;
const FIELD_BLANK: u16 = 39;

/// Packs an instance tag and a field id into one magic value.
const fn getter_magic(tag: u32, field: u16) -> u16 {
    ((tag as u16) << 6) | field
}

/// `Temporal.PlainDate.prototype` accessors.
pub(crate) const DATE_GETTERS: &[(&str, u16)] = &[
    ("calendarId", getter_magic(TAG_DATE, FIELD_CALENDAR_ID)),
    ("era", getter_magic(TAG_DATE, FIELD_ERA)),
    ("eraYear", getter_magic(TAG_DATE, FIELD_ERA_YEAR)),
    ("year", getter_magic(TAG_DATE, FIELD_YEAR)),
    ("month", getter_magic(TAG_DATE, FIELD_MONTH)),
    ("monthCode", getter_magic(TAG_DATE, FIELD_MONTH_CODE)),
    ("day", getter_magic(TAG_DATE, FIELD_DAY)),
    ("dayOfWeek", getter_magic(TAG_DATE, FIELD_DAY_OF_WEEK)),
    ("dayOfYear", getter_magic(TAG_DATE, FIELD_DAY_OF_YEAR)),
    ("weekOfYear", getter_magic(TAG_DATE, FIELD_WEEK_OF_YEAR)),
    ("yearOfWeek", getter_magic(TAG_DATE, FIELD_YEAR_OF_WEEK)),
    ("daysInWeek", getter_magic(TAG_DATE, FIELD_DAYS_IN_WEEK)),
    ("daysInMonth", getter_magic(TAG_DATE, FIELD_DAYS_IN_MONTH)),
    ("daysInYear", getter_magic(TAG_DATE, FIELD_DAYS_IN_YEAR)),
    ("monthsInYear", getter_magic(TAG_DATE, FIELD_MONTHS_IN_YEAR)),
    ("inLeapYear", getter_magic(TAG_DATE, FIELD_IN_LEAP_YEAR)),
];

/// `Temporal.PlainTime.prototype` accessors.
pub(crate) const TIME_GETTERS: &[(&str, u16)] = &[
    ("hour", getter_magic(TAG_TIME, FIELD_HOUR)),
    ("minute", getter_magic(TAG_TIME, FIELD_MINUTE)),
    ("second", getter_magic(TAG_TIME, FIELD_SECOND)),
    ("millisecond", getter_magic(TAG_TIME, FIELD_MILLISECOND)),
    ("microsecond", getter_magic(TAG_TIME, FIELD_MICROSECOND)),
    ("nanosecond", getter_magic(TAG_TIME, FIELD_NANOSECOND)),
];

/// `Temporal.PlainDateTime.prototype` accessors.
pub(crate) const DATETIME_GETTERS: &[(&str, u16)] = &[
    ("calendarId", getter_magic(TAG_DATETIME, FIELD_CALENDAR_ID)),
    ("era", getter_magic(TAG_DATETIME, FIELD_ERA)),
    ("eraYear", getter_magic(TAG_DATETIME, FIELD_ERA_YEAR)),
    ("year", getter_magic(TAG_DATETIME, FIELD_YEAR)),
    ("month", getter_magic(TAG_DATETIME, FIELD_MONTH)),
    ("monthCode", getter_magic(TAG_DATETIME, FIELD_MONTH_CODE)),
    ("day", getter_magic(TAG_DATETIME, FIELD_DAY)),
    ("dayOfWeek", getter_magic(TAG_DATETIME, FIELD_DAY_OF_WEEK)),
    ("dayOfYear", getter_magic(TAG_DATETIME, FIELD_DAY_OF_YEAR)),
    ("weekOfYear", getter_magic(TAG_DATETIME, FIELD_WEEK_OF_YEAR)),
    ("yearOfWeek", getter_magic(TAG_DATETIME, FIELD_YEAR_OF_WEEK)),
    ("daysInWeek", getter_magic(TAG_DATETIME, FIELD_DAYS_IN_WEEK)),
    (
        "daysInMonth",
        getter_magic(TAG_DATETIME, FIELD_DAYS_IN_MONTH),
    ),
    ("daysInYear", getter_magic(TAG_DATETIME, FIELD_DAYS_IN_YEAR)),
    (
        "monthsInYear",
        getter_magic(TAG_DATETIME, FIELD_MONTHS_IN_YEAR),
    ),
    ("inLeapYear", getter_magic(TAG_DATETIME, FIELD_IN_LEAP_YEAR)),
    ("hour", getter_magic(TAG_DATETIME, FIELD_HOUR)),
    ("minute", getter_magic(TAG_DATETIME, FIELD_MINUTE)),
    ("second", getter_magic(TAG_DATETIME, FIELD_SECOND)),
    ("millisecond", getter_magic(TAG_DATETIME, FIELD_MILLISECOND)),
    ("microsecond", getter_magic(TAG_DATETIME, FIELD_MICROSECOND)),
    ("nanosecond", getter_magic(TAG_DATETIME, FIELD_NANOSECOND)),
];

/// `Temporal.PlainYearMonth.prototype` accessors.
pub(crate) const YEAR_MONTH_GETTERS: &[(&str, u16)] = &[
    (
        "calendarId",
        getter_magic(TAG_YEAR_MONTH, FIELD_CALENDAR_ID),
    ),
    ("era", getter_magic(TAG_YEAR_MONTH, FIELD_ERA)),
    ("eraYear", getter_magic(TAG_YEAR_MONTH, FIELD_ERA_YEAR)),
    ("year", getter_magic(TAG_YEAR_MONTH, FIELD_YEAR)),
    ("month", getter_magic(TAG_YEAR_MONTH, FIELD_MONTH)),
    ("monthCode", getter_magic(TAG_YEAR_MONTH, FIELD_MONTH_CODE)),
    (
        "daysInMonth",
        getter_magic(TAG_YEAR_MONTH, FIELD_DAYS_IN_MONTH),
    ),
    (
        "daysInYear",
        getter_magic(TAG_YEAR_MONTH, FIELD_DAYS_IN_YEAR),
    ),
    (
        "monthsInYear",
        getter_magic(TAG_YEAR_MONTH, FIELD_MONTHS_IN_YEAR),
    ),
    (
        "inLeapYear",
        getter_magic(TAG_YEAR_MONTH, FIELD_IN_LEAP_YEAR),
    ),
];

/// `Temporal.PlainMonthDay.prototype` accessors.
pub(crate) const MONTH_DAY_GETTERS: &[(&str, u16)] = &[
    ("calendarId", getter_magic(TAG_MONTH_DAY, FIELD_CALENDAR_ID)),
    ("day", getter_magic(TAG_MONTH_DAY, FIELD_DAY)),
    ("monthCode", getter_magic(TAG_MONTH_DAY, FIELD_MONTH_CODE)),
];

/// `Temporal.Duration.prototype` accessors.
pub(crate) const DURATION_GETTERS: &[(&str, u16)] = &[
    ("years", getter_magic(TAG_DURATION, FIELD_YEARS)),
    ("months", getter_magic(TAG_DURATION, FIELD_MONTHS)),
    ("weeks", getter_magic(TAG_DURATION, FIELD_WEEKS)),
    ("days", getter_magic(TAG_DURATION, FIELD_DAYS)),
    ("hours", getter_magic(TAG_DURATION, FIELD_HOURS)),
    ("minutes", getter_magic(TAG_DURATION, FIELD_MINUTES)),
    ("seconds", getter_magic(TAG_DURATION, FIELD_SECONDS)),
    (
        "milliseconds",
        getter_magic(TAG_DURATION, FIELD_MILLISECONDS),
    ),
    (
        "microseconds",
        getter_magic(TAG_DURATION, FIELD_MICROSECONDS),
    ),
    ("nanoseconds", getter_magic(TAG_DURATION, FIELD_NANOSECONDS)),
    ("sign", getter_magic(TAG_DURATION, FIELD_SIGN)),
    ("blank", getter_magic(TAG_DURATION, FIELD_BLANK)),
];

/// `Temporal.Instant.prototype` accessors.
pub(crate) const INSTANT_GETTERS: &[(&str, u16)] = &[
    (
        "epochMilliseconds",
        getter_magic(TAG_INSTANT, FIELD_EPOCH_MILLISECONDS),
    ),
    (
        "epochNanoseconds",
        getter_magic(TAG_INSTANT, FIELD_EPOCH_NANOSECONDS),
    ),
];

/// `Temporal.ZonedDateTime.prototype` accessors.
pub(crate) const ZONED_GETTERS: &[(&str, u16)] = &[
    (
        "epochMilliseconds",
        getter_magic(TAG_ZONED, FIELD_EPOCH_MILLISECONDS),
    ),
    (
        "epochNanoseconds",
        getter_magic(TAG_ZONED, FIELD_EPOCH_NANOSECONDS),
    ),
    ("timeZoneId", getter_magic(TAG_ZONED, FIELD_TIME_ZONE_ID)),
    ("calendarId", getter_magic(TAG_ZONED, FIELD_CALENDAR_ID)),
    ("offset", getter_magic(TAG_ZONED, FIELD_OFFSET)),
    (
        "offsetNanoseconds",
        getter_magic(TAG_ZONED, FIELD_OFFSET_NANOSECONDS),
    ),
    ("hoursInDay", getter_magic(TAG_ZONED, FIELD_HOURS_IN_DAY)),
    ("era", getter_magic(TAG_ZONED, FIELD_ERA)),
    ("eraYear", getter_magic(TAG_ZONED, FIELD_ERA_YEAR)),
    ("year", getter_magic(TAG_ZONED, FIELD_YEAR)),
    ("month", getter_magic(TAG_ZONED, FIELD_MONTH)),
    ("monthCode", getter_magic(TAG_ZONED, FIELD_MONTH_CODE)),
    ("day", getter_magic(TAG_ZONED, FIELD_DAY)),
    ("dayOfWeek", getter_magic(TAG_ZONED, FIELD_DAY_OF_WEEK)),
    ("dayOfYear", getter_magic(TAG_ZONED, FIELD_DAY_OF_YEAR)),
    ("weekOfYear", getter_magic(TAG_ZONED, FIELD_WEEK_OF_YEAR)),
    ("yearOfWeek", getter_magic(TAG_ZONED, FIELD_YEAR_OF_WEEK)),
    ("daysInWeek", getter_magic(TAG_ZONED, FIELD_DAYS_IN_WEEK)),
    ("daysInMonth", getter_magic(TAG_ZONED, FIELD_DAYS_IN_MONTH)),
    ("daysInYear", getter_magic(TAG_ZONED, FIELD_DAYS_IN_YEAR)),
    (
        "monthsInYear",
        getter_magic(TAG_ZONED, FIELD_MONTHS_IN_YEAR),
    ),
    ("inLeapYear", getter_magic(TAG_ZONED, FIELD_IN_LEAP_YEAR)),
    ("hour", getter_magic(TAG_ZONED, FIELD_HOUR)),
    ("minute", getter_magic(TAG_ZONED, FIELD_MINUTE)),
    ("second", getter_magic(TAG_ZONED, FIELD_SECOND)),
    ("millisecond", getter_magic(TAG_ZONED, FIELD_MILLISECOND)),
    ("microsecond", getter_magic(TAG_ZONED, FIELD_MICROSECOND)),
    ("nanosecond", getter_magic(TAG_ZONED, FIELD_NANOSECOND)),
];

/// A decoded Temporal instance, one variant per internal slot tag.
enum TemporalValue {
    Date(PlainDate),
    Time(PlainTime),
    DateTime(PlainDateTime),
    YearMonth(PlainYearMonth),
    MonthDay(PlainMonthDay),
    Duration(Duration),
    Instant(Instant),
    Zoned(ZonedDateTime),
}

/// Reads the Temporal instance stored in `value` under `tag`.
#[optimize(size)]
fn read_temporal(vm: &Vm, value: Value, tag: u32) -> R<TemporalValue> {
    let decoded = match tag {
        TAG_DATE => TemporalValue::Date(read_date(vm, value)?),
        TAG_TIME => TemporalValue::Time(read_time(vm, value)?),
        TAG_DATETIME => TemporalValue::DateTime(read_datetime(vm, value)?),
        TAG_YEAR_MONTH => TemporalValue::YearMonth(read_year_month(vm, value)?),
        TAG_MONTH_DAY => TemporalValue::MonthDay(read_month_day(vm, value)?),
        TAG_DURATION => TemporalValue::Duration(read_duration(vm, value)?),
        TAG_INSTANT => TemporalValue::Instant(read_instant(vm, value)?),
        TAG_ZONED => TemporalValue::Zoned(read_zoned(vm, value)?),
        _ => return Err(err(ErrorKind::InternalError, "unknown Temporal type tag")),
    };
    Ok(decoded)
}

/// Converts an integral field into a JavaScript number.
fn int<T: Into<i64>>(value: T) -> Value {
    Value::from_i32(value.into() as i32)
}

/// Converts an optional integral field into a JavaScript number or undefined.
fn opt_int<T: Into<i64>>(value: Option<T>) -> Value {
    match value {
        Some(field) => int(field),
        None => Value::UNDEFINED,
    }
}

/// Converts a nanosecond count into a JavaScript BigInt.
fn bigint(vm: &mut Vm, value: i128) -> Value {
    let big = crate::bigint::BigInt::from(value);
    Value::from_bigint(vm.heap.alloc_bigint(big))
}

/// Reports a field installed on a type that does not carry it.
#[optimize(size)]
fn unsupported(field: u16) -> R<Value> {
    Err(err(
        ErrorKind::InternalError,
        &format!("Temporal field {field} is not available on this type"),
    ))
}

/// Reads an optional `era` field.
macro_rules! era_of {
    ($vm:ident, $value:expr) => {
        match $value.era() {
            Some(era) => text_value($vm, era.as_str()),
            None => Value::UNDEFINED,
        }
    };
}

/// Reads a `Temporal.PlainDate` field.
#[optimize(size)]
fn date_fields(vm: &mut Vm, d: &PlainDate, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_CALENDAR_ID => text_value(vm, d.calendar().identifier()),
        FIELD_ERA => era_of!(vm, d),
        FIELD_ERA_YEAR => opt_int(d.era_year()),
        FIELD_YEAR => int(d.year()),
        FIELD_MONTH => int(d.month()),
        FIELD_MONTH_CODE => text_value(vm, d.month_code().as_str()),
        FIELD_DAY => int(d.day()),
        FIELD_DAY_OF_WEEK => int(d.day_of_week()),
        FIELD_DAY_OF_YEAR => int(d.day_of_year()),
        FIELD_WEEK_OF_YEAR => opt_int(d.week_of_year()),
        FIELD_YEAR_OF_WEEK => opt_int(d.year_of_week()),
        FIELD_DAYS_IN_WEEK => int(d.days_in_week()),
        FIELD_DAYS_IN_MONTH => int(d.days_in_month()),
        FIELD_DAYS_IN_YEAR => int(d.days_in_year()),
        FIELD_MONTHS_IN_YEAR => int(d.months_in_year()),
        FIELD_IN_LEAP_YEAR => bool_value(d.in_leap_year()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.PlainTime` field.
#[optimize(size)]
fn time_fields(_vm: &mut Vm, t: &PlainTime, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_HOUR => int(t.hour()),
        FIELD_MINUTE => int(t.minute()),
        FIELD_SECOND => int(t.second()),
        FIELD_MILLISECOND => int(t.millisecond()),
        FIELD_MICROSECOND => int(t.microsecond()),
        FIELD_NANOSECOND => int(t.nanosecond()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.PlainDateTime` field.
#[optimize(size)]
fn datetime_fields(vm: &mut Vm, dt: &PlainDateTime, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_CALENDAR_ID => text_value(vm, dt.calendar().identifier()),
        FIELD_ERA => era_of!(vm, dt),
        FIELD_ERA_YEAR => opt_int(dt.era_year()),
        FIELD_YEAR => int(dt.year()),
        FIELD_MONTH => int(dt.month()),
        FIELD_MONTH_CODE => text_value(vm, dt.month_code().as_str()),
        FIELD_DAY => int(dt.day()),
        FIELD_DAY_OF_WEEK => int(dt.day_of_week()),
        FIELD_DAY_OF_YEAR => int(dt.day_of_year()),
        FIELD_WEEK_OF_YEAR => opt_int(dt.week_of_year()),
        FIELD_YEAR_OF_WEEK => opt_int(dt.year_of_week()),
        FIELD_DAYS_IN_WEEK => int(dt.days_in_week()),
        FIELD_DAYS_IN_MONTH => int(dt.days_in_month()),
        FIELD_DAYS_IN_YEAR => int(dt.days_in_year()),
        FIELD_MONTHS_IN_YEAR => int(dt.months_in_year()),
        FIELD_IN_LEAP_YEAR => bool_value(dt.in_leap_year()),
        FIELD_HOUR => int(dt.hour()),
        FIELD_MINUTE => int(dt.minute()),
        FIELD_SECOND => int(dt.second()),
        FIELD_MILLISECOND => int(dt.millisecond()),
        FIELD_MICROSECOND => int(dt.microsecond()),
        FIELD_NANOSECOND => int(dt.nanosecond()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.PlainYearMonth` field.
#[optimize(size)]
fn year_month_fields(vm: &mut Vm, ym: &PlainYearMonth, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_CALENDAR_ID => text_value(vm, ym.calendar_id()),
        FIELD_ERA => era_of!(vm, ym),
        FIELD_ERA_YEAR => opt_int(ym.era_year()),
        FIELD_YEAR => int(ym.year()),
        FIELD_MONTH => int(ym.month()),
        FIELD_MONTH_CODE => text_value(vm, ym.month_code().as_str()),
        FIELD_DAYS_IN_MONTH => int(ym.days_in_month()),
        FIELD_DAYS_IN_YEAR => int(ym.days_in_year()),
        FIELD_MONTHS_IN_YEAR => int(ym.months_in_year()),
        FIELD_IN_LEAP_YEAR => bool_value(ym.in_leap_year()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.PlainMonthDay` field.
#[optimize(size)]
fn month_day_fields(vm: &mut Vm, md: &PlainMonthDay, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_CALENDAR_ID => text_value(vm, md.calendar_id()),
        FIELD_DAY => int(md.day()),
        FIELD_MONTH_CODE => text_value(vm, md.month_code().as_str()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.Duration` field.
#[optimize(size)]
fn duration_fields(_vm: &mut Vm, d: &Duration, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_YEARS => Value::from_number(d.years() as f64),
        FIELD_MONTHS => Value::from_number(d.months() as f64),
        FIELD_WEEKS => Value::from_number(d.weeks() as f64),
        FIELD_DAYS => Value::from_number(d.days() as f64),
        FIELD_HOURS => Value::from_number(d.hours() as f64),
        FIELD_MINUTES => Value::from_number(d.minutes() as f64),
        FIELD_SECONDS => Value::from_number(d.seconds() as f64),
        FIELD_MILLISECONDS => Value::from_number(d.milliseconds() as f64),
        FIELD_MICROSECONDS => Value::from_number(d.microseconds() as f64),
        FIELD_NANOSECONDS => Value::from_number(d.nanoseconds() as f64),
        FIELD_SIGN => {
            let sign = match d.sign() {
                Sign::Positive => 1,
                Sign::Zero => 0,
                Sign::Negative => -1,
            };
            int(sign)
        }
        FIELD_BLANK => bool_value(d.is_zero()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.Instant` field.
#[optimize(size)]
fn instant_fields(vm: &mut Vm, i: &Instant, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_EPOCH_MILLISECONDS => Value::from_number(i.epoch_milliseconds() as f64),
        FIELD_EPOCH_NANOSECONDS => bigint(vm, i.as_i128()),
        _ => return unsupported(field),
    })
}

/// Reads a `Temporal.ZonedDateTime` field.
#[optimize(size)]
fn zoned_fields(vm: &mut Vm, z: &ZonedDateTime, field: u16) -> R<Value> {
    Ok(match field {
        FIELD_EPOCH_MILLISECONDS => Value::from_number(z.epoch_milliseconds() as f64),
        FIELD_EPOCH_NANOSECONDS => bigint(vm, z.epoch_nanoseconds().as_i128()),
        FIELD_TIME_ZONE_ID => {
            let id = z.time_zone().identifier().map_err(temporal_error)?;
            text_value(vm, &id)
        }
        FIELD_CALENDAR_ID => text_value(vm, z.calendar().identifier()),
        FIELD_OFFSET => text_value(vm, &z.offset()),
        FIELD_OFFSET_NANOSECONDS => Value::from_number(z.offset_nanoseconds() as f64),
        FIELD_HOURS_IN_DAY => Value::from_number(z.hours_in_day().map_err(temporal_error)?),
        FIELD_ERA => era_of!(vm, z),
        FIELD_ERA_YEAR => opt_int(z.era_year()),
        FIELD_YEAR => int(z.year()),
        FIELD_MONTH => int(z.month()),
        FIELD_MONTH_CODE => text_value(vm, z.month_code().as_str()),
        FIELD_DAY => int(z.day()),
        FIELD_DAY_OF_WEEK => int(z.day_of_week()),
        FIELD_DAY_OF_YEAR => int(z.day_of_year()),
        FIELD_WEEK_OF_YEAR => opt_int(z.week_of_year()),
        FIELD_YEAR_OF_WEEK => opt_int(z.year_of_week()),
        FIELD_DAYS_IN_WEEK => int(z.days_in_week()),
        FIELD_DAYS_IN_MONTH => int(z.days_in_month()),
        FIELD_DAYS_IN_YEAR => int(z.days_in_year()),
        FIELD_MONTHS_IN_YEAR => int(z.months_in_year()),
        FIELD_IN_LEAP_YEAR => bool_value(z.in_leap_year()),
        FIELD_HOUR => int(z.hour()),
        FIELD_MINUTE => int(z.minute()),
        FIELD_SECOND => int(z.second()),
        FIELD_MILLISECOND => int(z.millisecond()),
        FIELD_MICROSECOND => int(z.microsecond()),
        FIELD_NANOSECOND => int(z.nanosecond()),
        _ => return unsupported(field),
    })
}

/// Reads the field selected by a magic value from a decoded instance.
#[optimize(size)]
fn field_value(vm: &mut Vm, value: &TemporalValue, field: u16) -> R<Value> {
    match value {
        TemporalValue::Date(d) => date_fields(vm, d, field),
        TemporalValue::Time(t) => time_fields(vm, t, field),
        TemporalValue::DateTime(dt) => datetime_fields(vm, dt, field),
        TemporalValue::YearMonth(ym) => year_month_fields(vm, ym, field),
        TemporalValue::MonthDay(md) => month_day_fields(vm, md, field),
        TemporalValue::Duration(d) => duration_fields(vm, d, field),
        TemporalValue::Instant(i) => instant_fields(vm, i, field),
        TemporalValue::Zoned(z) => zoned_fields(vm, z, field),
    }
}

/// Reads one Temporal prototype accessor selected by a magic value.
#[optimize(size)]
pub(crate) fn temporal_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> R<Value> {
    let tag = u32::from(magic >> 6);
    let field = magic & 0x3F;
    let value = read_temporal(vm, this, tag)?;
    field_value(vm, &value, field)
}
