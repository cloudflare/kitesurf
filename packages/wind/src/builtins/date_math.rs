// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 date calendar math and formatting.

use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::error::{ErrorKind, JsError, push_padded_u32};
use crate::platform::math;

pub use super::date::parse::{parse_date, parse_date_with_offset};

/// Milliseconds in one second.
pub const MS_PER_SECOND: f64 = 1_000.0;
/// Milliseconds in one minute.
pub const MS_PER_MINUTE: f64 = 60_000.0;
/// Milliseconds in one hour.
pub const MS_PER_HOUR: f64 = 3_600_000.0;
/// Milliseconds in one day.
pub const MS_PER_DAY: f64 = 86_400_000.0;
/// Largest valid absolute ECMAScript time value.
pub const MAX_TIME_VALUE: f64 = 8.64e15;

const MONTH_START: [f64; 12] = [
    0.0, 31.0, 59.0, 90.0, 120.0, 151.0, 181.0, 212.0, 243.0, 273.0, 304.0, 334.0,
];
const MONTH_START_I32: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
#[inline]
fn modulo(n: f64, d: f64) -> f64 {
    n - math::floor(n / d) * d
}
/// Applies ECMAScript `TimeClip`: truncates toward zero and rejects out-of-range times.
#[inline]
pub fn time_clip(time: f64) -> f64 {
    let clipped = math::trunc(time);
    if clipped.abs() <= MAX_TIME_VALUE {
        if clipped == 0.0 { 0.0 } else { clipped }
    } else {
        f64::NAN
    }
}
/// ECMAScript `Day(t)`: number of whole days since the epoch.
pub fn day(t: f64) -> f64 {
    math::floor(t / MS_PER_DAY)
}
/// ECMAScript `TimeWithinDay(t)`: milliseconds since local midnight.
pub fn time_within_day(t: f64) -> f64 {
    modulo(t, MS_PER_DAY)
}
#[inline]
fn is_leap_year(y: f64) -> bool {
    y % 4.0 == 0.0 && (y % 100.0 != 0.0 || y % 400.0 == 0.0)
}
/// ECMAScript `DaysInYear(y)`.
pub fn days_in_year(y: f64) -> f64 {
    if !y.is_finite() {
        return f64::NAN;
    }
    if is_leap_year(y) { 366.0 } else { 365.0 }
}
#[inline]
fn day_from_year_i64(y: i64) -> i64 {
    365 * (y - 1970) + (y - 1969).div_euclid(4) - (y - 1901).div_euclid(100)
        + (y - 1601).div_euclid(400)
}

#[inline]
pub(crate) fn make_day_i64(year: i64, month: i64, date: i64) -> i64 {
    let ym = year + month.div_euclid(12);
    let mn = month.rem_euclid(12) as usize;
    let leap = i64::from(mn >= 2 && (ym & 3) == 0 && (ym % 100 != 0 || ym % 400 == 0));
    day_from_year_i64(ym) + i64::from(MONTH_START_I32[mn]) + leap + date - 1
}

/// ECMAScript `DayFromYear(y)`.
pub fn day_from_year(y: f64) -> f64 {
    if !y.is_finite() {
        return f64::NAN;
    }
    365.0 * (y - 1970.0) + math::floor((y - 1969.0) / 4.0) - math::floor((y - 1901.0) / 100.0)
        + math::floor((y - 1601.0) / 400.0)
}
/// ECMAScript `TimeFromYear(y)`.
pub fn time_from_year(y: f64) -> f64 {
    MS_PER_DAY * day_from_year(y)
}
#[optimize(size)]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}
fn days_to_civil(t: f64) -> Option<(i64, u32, u32)> {
    let days = day(t);
    (t.is_finite() && days.abs() <= 1.0e12).then(|| civil_from_days(days as i64))
}
/// ECMAScript `YearFromTime(t)`.
#[optimize(size)]
pub fn year_from_time(t: f64) -> f64 {
    if let Some((year, _, _)) = days_to_civil(t) {
        return year as f64;
    }
    if !t.is_finite() {
        return f64::NAN;
    }
    math::floor(day(t) / 365.2425 + 1970.0)
}
/// ECMAScript `MonthFromTime(t)`, zero-based (`0` is January).
pub fn month_from_time(t: f64) -> f64 {
    days_to_civil(t)
        .map(|(_, month, _)| f64::from(month - 1))
        .unwrap_or(f64::NAN)
}
/// ECMAScript `DateFromTime(t)`, one-based day of month.
pub fn date_from_time(t: f64) -> f64 {
    days_to_civil(t)
        .map(|(_, _, date)| f64::from(date))
        .unwrap_or(f64::NAN)
}
/// ECMAScript `WeekDay(t)`, where `0` is Sunday.
pub fn week_day(t: f64) -> f64 {
    let days = day(t);
    if !days.is_finite() {
        return f64::NAN;
    }
    math::rem_euclid(math::rem_euclid(days, 7.0) + 4.0, 7.0)
}
/// ECMAScript `HourFromTime(t)`.
pub fn hour_from_time(t: f64) -> f64 {
    math::floor(modulo(t, MS_PER_DAY) / MS_PER_HOUR)
}
/// ECMAScript `MinFromTime(t)`.
pub fn min_from_time(t: f64) -> f64 {
    math::floor(modulo(t, MS_PER_HOUR) / MS_PER_MINUTE)
}
/// ECMAScript `SecFromTime(t)`.
pub fn sec_from_time(t: f64) -> f64 {
    math::floor(modulo(t, MS_PER_MINUTE) / MS_PER_SECOND)
}
/// ECMAScript `msFromTime(t)`.
pub fn ms_from_time(t: f64) -> f64 {
    modulo(t, MS_PER_SECOND)
}
/// Short aliases for the time-part functions.
pub use self::{hour_from_time as hour, min_from_time as min, ms_from_time as ms, sec_from_time as sec};
/// ECMAScript `MakeTime(hour, min, sec, ms)`.
#[optimize(size)]
pub fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !hour.is_finite() || !min.is_finite() || !sec.is_finite() || !ms.is_finite() {
        return f64::NAN;
    }
    math::trunc(hour) * MS_PER_HOUR
        + math::trunc(min) * MS_PER_MINUTE
        + math::trunc(sec) * MS_PER_SECOND
        + math::trunc(ms)
}
/// ECMAScript `MakeDay(year, month, date)`.
#[optimize(size)]
pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !date.is_finite() {
        return f64::NAN;
    }
    let y = math::trunc(year);
    let m = math::trunc(month);
    let dt = math::trunc(date);
    if y.abs() <= 1.0e9 && m.abs() <= 1.0e9 && dt.abs() <= 1.0e9 {
        return make_day_i64(y as i64, m as i64, dt as i64) as f64;
    }
    let ym = y + math::floor(m / 12.0);
    let index = modulo(m, 12.0);
    let mn = if index >= 12.0 { 0.0 } else { index };
    let leap = is_leap_year(ym) && mn >= 2.0;
    let leap_day = if leap { 1.0 } else { 0.0 };
    let start = MONTH_START[mn as usize] + leap_day;
    day_from_year(ym) + start + dt - 1.0
}
/// ECMAScript `MakeDate(day, time)`.
pub fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    day * MS_PER_DAY + time
}
struct DateTime {
    year: i64,
    month: u32,
    day: u32,
    week_day: u32,
    hour: u32,
    min: u32,
    sec: u32,
    ms: u32,
}
#[optimize(size)]
fn split_utc(t: f64) -> Option<DateTime> {
    let clipped = time_clip(t);
    if !clipped.is_finite() {
        return None;
    }
    let total = clipped as i64;
    let days = total.div_euclid(86_400_000);
    let within = total.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let week_day = (days + 4).rem_euclid(7) as u32;
    Some(DateTime {
        year,
        month,
        day,
        week_day,
        hour: (within / 3_600_000) as u32,
        min: ((within / 60_000) % 60) as u32,
        sec: ((within / 1_000) % 60) as u32,
        ms: (within % 1_000) as u32,
    })
}
/// Formats `t` as a quoted JSON ISO-8601 UTC string into `out` and returns its byte length.
/// Returns `None` for non-finite or out-of-range times, which serialize as JSON `null`.
pub(crate) fn format_iso_json_bytes(t: f64, out: &mut [u8; 29]) -> Option<usize> {
    const DIGITS2: &[u8; 200] = b"\
0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";
    let parts = split_utc(t)?;
    let mut pos = 0usize;
    out[pos] = b'"';
    pos += 1;
    let put2 = |buf: &mut [u8; 29], p: &mut usize, v: u32| {
        let i = (v as usize) * 2;
        buf[*p] = DIGITS2[i];
        buf[*p + 1] = DIGITS2[i + 1];
        *p += 2;
    };
    if (0..=9_999).contains(&parts.year) {
        let y = parts.year as u32;
        put2(out, &mut pos, y / 100);
        put2(out, &mut pos, y % 100);
    } else {
        out[pos] = if parts.year < 0 { b'-' } else { b'+' };
        pos += 1;
        let y = parts.year.unsigned_abs() as u32;
        put2(out, &mut pos, y / 10_000);
        put2(out, &mut pos, (y / 100) % 100);
        put2(out, &mut pos, y % 100);
    }
    out[pos] = b'-';
    pos += 1;
    put2(out, &mut pos, parts.month);
    out[pos] = b'-';
    pos += 1;
    put2(out, &mut pos, parts.day);
    out[pos] = b'T';
    pos += 1;
    put2(out, &mut pos, parts.hour);
    out[pos] = b':';
    pos += 1;
    put2(out, &mut pos, parts.min);
    out[pos] = b':';
    pos += 1;
    put2(out, &mut pos, parts.sec);
    out[pos] = b'.';
    pos += 1;
    out[pos] = b'0' + (parts.ms / 100) as u8;
    pos += 1;
    put2(out, &mut pos, parts.ms % 100);
    out[pos] = b'Z';
    out[pos + 1] = b'"';
    Some(pos + 2)
}
fn year_iso(year: i64) -> String {
    let mut out = String::with_capacity(7);
    if (0..=9_999).contains(&year) {
        push_padded_u32(&mut out, year as u32, 4);
    } else {
        out.push(if year < 0 { '-' } else { '+' });
        push_padded_u32(&mut out, year.unsigned_abs() as u32, 6);
    }
    out
}
fn year_utc(year: i64) -> String {
    let mut out = String::with_capacity(5);
    if year < 0 {
        out.push('-');
    }
    push_padded_u32(&mut out, year.unsigned_abs() as u32, 4);
    out
}
/// Formats `t` as an ISO-8601 UTC string, throwing `RangeError` for an invalid time.
#[optimize(size)]
pub fn to_iso_string(t: f64) -> Result<String, JsError> {
    let Some(parts) = split_utc(t) else {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid time value"));
    };
    let mut out = String::with_capacity(24);
    out.push_str(&year_iso(parts.year));
    out.push('-');
    push_padded_u32(&mut out, parts.month, 2);
    out.push('-');
    push_padded_u32(&mut out, parts.day, 2);
    out.push('T');
    push_padded_u32(&mut out, parts.hour, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.min, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.sec, 2);
    out.push('.');
    push_padded_u32(&mut out, parts.ms, 3);
    out.push('Z');
    Ok(out)
}
/// Formats `t` like `Date.prototype.toUTCString` (UTC calendar fields).
#[optimize(size)]
pub fn to_utc_string(t: f64) -> String {
    let Some(parts) = split_utc(t) else {
        return "Invalid Date".to_owned();
    };
    let weekday = WEEKDAYS[parts.week_day as usize];
    let month = MONTH_NAMES[(parts.month - 1) as usize];
    let year = year_utc(parts.year);
    let mut out = String::with_capacity(29);
    out.push_str(weekday);
    out.push_str(", ");
    push_padded_u32(&mut out, parts.day, 2);
    out.push(' ');
    out.push_str(month);
    out.push(' ');
    out.push_str(&year);
    out.push(' ');
    push_padded_u32(&mut out, parts.hour, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.min, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.sec, 2);
    out.push_str(" GMT");
    out
}
/// Formats `t` like `Date.prototype.toDateString` (UTC calendar fields).
#[optimize(size)]
pub fn to_date_string(t: f64) -> String {
    let Some(parts) = split_utc(t) else {
        return "Invalid Date".to_owned();
    };
    let weekday = WEEKDAYS[parts.week_day as usize];
    let month = MONTH_NAMES[(parts.month - 1) as usize];
    let year = year_utc(parts.year);
    let mut out = String::with_capacity(16);
    out.push_str(weekday);
    out.push(' ');
    out.push_str(month);
    out.push(' ');
    push_padded_u32(&mut out, parts.day, 2);
    out.push(' ');
    out.push_str(&year);
    out
}
/// Formats the local time `t` like `Date.prototype.toTimeString`. The host tells only the offset
/// of its time zone, and the specification lets the name be left out.
#[optimize(size)]
pub fn to_time_string(t: f64, offset_ms: i32) -> String {
    let Some(parts) = split_utc(t) else {
        return "Invalid Date".to_owned();
    };
    let sign = if offset_ms < 0 { '-' } else { '+' };
    let minutes = offset_ms.unsigned_abs() / 60_000;
    let zone = if offset_ms == 0 {
        " (Coordinated Universal Time)"
    } else {
        ""
    };
    let mut out = String::with_capacity(40);
    push_padded_u32(&mut out, parts.hour, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.min, 2);
    out.push(':');
    push_padded_u32(&mut out, parts.sec, 2);
    out.push_str(" GMT");
    out.push(sign);
    push_padded_u32(&mut out, minutes / 60, 2);
    push_padded_u32(&mut out, minutes % 60, 2);
    out.push_str(zone);
    out
}
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    fn date_from_year_check(year: i64, month: u32, day: u32) -> f64 {
        make_date(make_day(year as f64, f64::from(month - 1), f64::from(day)), 0.0)
    }
    #[test]
    fn calendar_math_matches_ecmascript() {
        assert_eq!(time_clip(1.9), 1.0); assert_eq!(time_clip(-1.9), -1.0); assert_eq!(time_clip(-0.0).to_bits(), 0.0f64.to_bits());
        assert!(time_clip(f64::NAN).is_nan() && time_clip(f64::INFINITY).is_nan());
        assert_eq!(time_clip(8.64e15), 8.64e15); assert_eq!(time_clip(-8.64e15), -8.64e15);
        assert!(time_clip(8.64e15 + 1.0).is_nan() && time_clip(-8.64e15 - 1.0).is_nan());
        assert_eq!(day(0.0), 0.0); assert_eq!(time_within_day(-1.0), 86_399_999.0);
        assert_eq!(year_from_time(0.0), 1970.0); assert_eq!(month_from_time(0.0), 0.0); assert_eq!(date_from_time(0.0), 1.0); assert_eq!(week_day(0.0), 4.0);
        assert_eq!(hour_from_time(-1.0), 23.0); assert_eq!(min_from_time(-1.0), 59.0); assert_eq!(sec_from_time(-1.0), 59.0); assert_eq!(ms_from_time(-1.0), 999.0);
        assert_eq!(hour(0.0), 0.0); assert_eq!(min(0.0), 0.0); assert_eq!(sec(0.0), 0.0); assert_eq!(ms(0.0), 0.0);
        assert_eq!(days_in_year(2000.0), 366.0); assert_eq!(days_in_year(1900.0), 365.0); assert_eq!(days_in_year(2024.0), 366.0); assert_eq!(days_in_year(2023.0), 365.0);
        assert_eq!(day_from_year(1970.0), 0.0); assert_eq!(day_from_year(2000.0), 10_957.0); assert_eq!(time_from_year(1970.0), 0.0);
        assert_eq!(year_from_time(date_from_year_check(2000, 1, 1)), 2000.0); assert_eq!(month_from_time(date_from_year_check(2024, 2, 29)), 1.0);
        assert_eq!(date_from_time(date_from_year_check(2024, 2, 29)), 29.0); assert_eq!(date_from_time(date_from_year_check(2023, 2, 29)), 1.0);
        assert_eq!(make_time(1.0, 2.0, 3.0, 4.0), 3_723_004.0); assert_eq!(make_time(24.0, 0.0, 0.0, 0.0), MS_PER_DAY); assert!(make_time(f64::NAN, 0.0, 0.0, 0.0).is_nan());
        let feb = make_day(2020.0, 1.0, 29.0); let march = make_day(2019.0, 1.0, 29.0); let wrapped = make_day(2020.0, -10.0, 1.0);
        assert_eq!(wrapped, make_day(2019.0, 2.0, 1.0)); assert_eq!(year_from_time(make_date(feb, 0.0)), 2020.0); assert_eq!(month_from_time(make_date(feb, 0.0)), 1.0);
        assert_eq!(month_from_time(make_date(march, 0.0)), 2.0); assert_eq!(date_from_time(make_date(march, 0.0)), 1.0); assert!(make_day(f64::INFINITY, 0.0, 1.0).is_nan());
        let max = 8.64e15;
        assert_eq!(year_from_time(max), 275_760.0); assert_eq!(month_from_time(max), 8.0); assert_eq!(date_from_time(max), 13.0);
        assert_eq!(year_from_time(-max), -271_821.0); assert_eq!(month_from_time(-max), 3.0); assert_eq!(date_from_time(-max), 20.0);
        assert_eq!(week_day(max), 6.0); assert_eq!(week_day(-max), 2.0);
    }
    #[test]
    fn string_formats_match_node_reference() {
        assert_eq!(to_iso_string(0.0).expect("epoch"), "1970-01-01T00:00:00.000Z");
        assert_eq!(to_iso_string(8.64e15).expect("max"), "+275760-09-13T00:00:00.000Z");
        assert_eq!(to_iso_string(-8.64e15).expect("min"), "-271821-04-20T00:00:00.000Z");
        assert_eq!(to_iso_string(date_from_year_check(0, 1, 1)).expect("zero"), "0000-01-01T00:00:00.000Z");
        assert_eq!(to_iso_string(date_from_year_check(10000, 1, 1)).expect("ext"), "+010000-01-01T00:00:00.000Z");
        assert_eq!(to_iso_string(f64::NAN).expect_err("nan").kind, ErrorKind::RangeError);
        assert_eq!(to_utc_string(0.0), "Thu, 01 Jan 1970 00:00:00 GMT"); assert_eq!(to_date_string(0.0), "Thu Jan 01 1970");
        assert_eq!(to_time_string(0.0, 0), "00:00:00 GMT+0000 (Coordinated Universal Time)");
        assert_eq!(to_utc_string(f64::NAN), "Invalid Date"); assert_eq!(to_date_string(f64::NAN), "Invalid Date"); assert_eq!(to_time_string(f64::NAN, 0), "Invalid Date");
        assert_eq!(to_utc_string(8.64e15), "Sat, 13 Sep 275760 00:00:00 GMT"); assert_eq!(to_utc_string(-8.64e15), "Tue, 20 Apr -271821 00:00:00 GMT");
    }
    #[cfg(feature = "local-date-parse")]
    #[test]
    fn parses_iso_and_legacy_dates() {
        let iso = [
            ("2019-01-01", 1_546_300_800_000.0), ("2019-01-01T00:00:00", 1_546_300_800_000.0),
            ("2019-01-01T00:00:00.123", 1_546_300_800_123.0), ("2019-01-01T00:00:00.123456Z", 1_546_300_800_123.0),
            ("2019-01-01T00:00:00Z", 1_546_300_800_000.0), ("2019-01-01T00:00:00z", 1_546_300_800_000.0),
            ("2019-01-01T00:00:00+02:00", 1_546_293_600_000.0), ("2019-01-01T00:00:00-0530", 1_546_320_600_000.0),
            ("2019-01-01T00:00:00+0200", 1_546_293_600_000.0), ("+275760-09-13T00:00:00.000Z", 8.64e15),
            ("-271821-04-20T00:00:00.000Z", -8.64e15), ("2019", 1_546_300_800_000.0), ("2019-01", 1_546_300_800_000.0),
            ("2019-02-29", 1_551_398_400_000.0), ("2020-01-01T24:00:00Z", 1_577_923_200_000.0),
            ("Mon, 25 Dec 1995 13:30:00 GMT", 819_898_200_000.0), ("Tue, 1 Jul 2003 10:52:37 +0200", 1_057_049_557_000.0),
            ("December 17, 1995 03:24:00", 819_170_640_000.0), ("1995/12/17", 819_158_400_000.0), ("01/02/2003", 1_041_465_600_000.0),
            ("Thu Jan 01 1970 00:00:00 GMT+0000 (UTC)", 0.0), ("Jan 1, 2020", 1_577_836_800_000.0), ("12/31/1999 23:59:59", 946_684_799_000.0),
            ("2020-01-01 12:00:00", 1_577_880_000_000.0), ("Mon Jan 01 2001", 978_307_200_000.0), ("Wed, 09 Feb 1994 22:23:32 GMT", 760_832_612_000.0),
            ("Wed, 09 Feb 1994 22:23:32 UT", 760_832_612_000.0), ("09 Feb 1994 22:23:32 EST", 760_850_612_000.0), ("09-Feb-1994 22:23:32 GMT", 760_832_612_000.0),
            ("Jan 1 2020 12:00 PM", 1_577_880_000_000.0), ("Jan 1 2020 12:00 AM", 1_577_836_800_000.0), ("2020 Jan 1", 1_577_836_800_000.0),
            ("1 Jan 2020", 1_577_836_800_000.0), ("Thu Jan 01 1970 00:00:00 GMT+0100 (CET)", -3_600_000.0), ("Jan 1", 978_307_200_000.0), ("123", -58_285_699_200_000.0),
        ];
        for (input, expected) in iso { assert_eq!(parse_date(input), expected, "{input}"); }
        assert!((parse_date("2020-1-1") - make_date(make_day(2020.0, 0.0, 1.0), 0.0)).abs() < 1.0);
        assert_eq!(parse_date_with_offset("2019-01-01T00:00:00", 3_600_000), 1_546_297_200_000.0);
        assert_eq!(parse_date_with_offset("2019-01-01", 3_600_000), 1_546_300_800_000.0);
        for input in ["2020-13-01", "2020-01-01T00:00:00+24:00", "2020-01-01T00:00:00+02", "2020-01-01T00Z", "2020-01-01T00:00:00+02:00junk", "", "   ", "not a date", "invalid", "31/12/1999", "Jan 1 2020 13:00 PM", "12:00:00"] {
            assert!(parse_date(input).is_nan(), "{input} should be invalid");
        }
        assert_eq!(parse_date("99/1/1"), 915_148_800_000.0); assert_eq!(parse_date("1/1/99"), 915_148_800_000.0);
    }
    #[cfg(feature = "local-date-parse")]
    #[test]
    fn legacy_negative_zero_year_and_unknown_leading_word() {
        assert_eq!(parse_date("-000000-01-01"), 978_307_200_000.0);
        assert_eq!(parse_date("-000000-02-03"), 981_158_400_000.0);
        assert_eq!(
            parse_date_with_offset("-000000-01-01", -28_800_000),
            978_336_000_000.0
        );
        assert_eq!(parse_date("foo 2020"), 1_577_836_800_000.0);
        assert_eq!(parse_date("foo foo 2020"), 1_577_836_800_000.0);
        assert_eq!(parse_date("foo Jan 2020"), 1_577_836_800_000.0);
        assert_eq!(parse_date("foo 12:34 2020"), 1_577_882_040_000.0);
        for input in [
            "-000000",
            "-000000-01-01T00:00:00",
            "foo",
            "foo 2020 bar",
            "2020 foo",
            "foo 2020 foo 1",
        ] {
            assert!(parse_date(input).is_nan(), "{input}");
        }
    }
    #[cfg(feature = "local-date-parse")]
    #[test]
    fn hour_24_needs_zero_subfields() {
        assert_eq!(parse_date("2000-01-01T24:00:00Z"), 946_771_200_000.0); assert_eq!(parse_date("Jan 1 2000 24:00:00"), 946_771_200_000.0);
        assert!(parse_date("2000-01-01T24:00:01Z").is_nan()); assert!(parse_date("2000-01-01T24:00:00.001Z").is_nan()); assert!(parse_date("Jan 1 2000 24:01").is_nan());
    }
}
