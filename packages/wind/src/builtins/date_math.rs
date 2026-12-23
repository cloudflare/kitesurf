// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 date calendar math, formatting, and ISO-8601/RFC-2822 parsing.

use crate::error::{ErrorKind, JsError};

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
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
#[inline]
fn modulo(n: f64, d: f64) -> f64 {
    n - (n / d).floor() * d
}
/// Applies ECMAScript `TimeClip`: truncates toward zero and rejects out-of-range times.
pub fn time_clip(time: f64) -> f64 {
    if !time.is_finite() {
        return f64::NAN;
    }
    let clipped = time.trunc();
    if clipped.abs() > MAX_TIME_VALUE {
        return f64::NAN;
    }
    if clipped == 0.0 { 0.0 } else { clipped }
}
/// ECMAScript `Day(t)`: number of whole days since the epoch.
pub fn day(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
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
/// ECMAScript `DayFromYear(y)`.
pub fn day_from_year(y: f64) -> f64 {
    if !y.is_finite() {
        return f64::NAN;
    }
    365.0 * (y - 1970.0) + ((y - 1969.0) / 4.0).floor() - ((y - 1901.0) / 100.0).floor()
        + ((y - 1601.0) / 400.0).floor()
}
/// ECMAScript `TimeFromYear(y)`.
pub fn time_from_year(y: f64) -> f64 {
    MS_PER_DAY * day_from_year(y)
}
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
    if !t.is_finite() {
        return None;
    }
    let days = day(t);
    if days.abs() > 1.0e12 {
        return None;
    }
    Some(civil_from_days(days as i64))
}
/// ECMAScript `YearFromTime(t)`.
pub fn year_from_time(t: f64) -> f64 {
    if let Some((year, _, _)) = days_to_civil(t) {
        return year as f64;
    }
    if !t.is_finite() {
        return f64::NAN;
    }
    (day(t) / 365.2425 + 1970.0).floor()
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
    (days.rem_euclid(7.0) + 4.0).rem_euclid(7.0)
}
/// ECMAScript `HourFromTime(t)`.
pub fn hour_from_time(t: f64) -> f64 {
    (modulo(t, MS_PER_DAY) / MS_PER_HOUR).floor()
}
/// ECMAScript `MinFromTime(t)`.
pub fn min_from_time(t: f64) -> f64 {
    (modulo(t, MS_PER_HOUR) / MS_PER_MINUTE).floor()
}
/// ECMAScript `SecFromTime(t)`.
pub fn sec_from_time(t: f64) -> f64 {
    (modulo(t, MS_PER_MINUTE) / MS_PER_SECOND).floor()
}
/// ECMAScript `msFromTime(t)`.
pub fn ms_from_time(t: f64) -> f64 {
    modulo(t, MS_PER_SECOND)
}
/// Short alias for [`hour_from_time`].
pub fn hour(t: f64) -> f64 {
    hour_from_time(t)
}
/// Short alias for [`min_from_time`].
pub fn min(t: f64) -> f64 {
    min_from_time(t)
}
/// Short alias for [`sec_from_time`].
pub fn sec(t: f64) -> f64 {
    sec_from_time(t)
}
/// Short alias for [`ms_from_time`].
pub fn ms(t: f64) -> f64 {
    ms_from_time(t)
}
/// ECMAScript `MakeTime(hour, min, sec, ms)`.
pub fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !hour.is_finite() || !min.is_finite() || !sec.is_finite() || !ms.is_finite() {
        return f64::NAN;
    }
    hour.trunc() * MS_PER_HOUR
        + min.trunc() * MS_PER_MINUTE
        + sec.trunc() * MS_PER_SECOND
        + ms.trunc()
}
fn month_start_day(year: f64, month_index: f64) -> f64 {
    let leap = is_leap_year(year) && month_index >= 2.0;
    MONTH_START[month_index as usize] + if leap { 1.0 } else { 0.0 }
}
/// ECMAScript `MakeDay(year, month, date)`.
pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !date.is_finite() {
        return f64::NAN;
    }
    let y = year.trunc();
    let m = month.trunc();
    let dt = date.trunc();
    let ym = y + (m / 12.0).floor();
    let mn = mo_month_index(m);
    day_from_year(ym) + month_start_day(ym, mn) + dt - 1.0
}
fn mo_month_index(m: f64) -> f64 {
    let index = modulo(m, 12.0);
    if index >= 12.0 { 0.0 } else { index }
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
fn year_iso(year: i64) -> String {
    if (0..=9_999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", year.unsigned_abs())
    } else {
        format!("+{year:06}")
    }
}
fn year_utc(year: i64) -> String {
    if year < 0 {
        format!("-{:04}", year.unsigned_abs())
    } else {
        format!("{year:04}")
    }
}
/// Formats `t` as an ISO-8601 UTC string, throwing `RangeError` for an invalid time.
pub fn to_iso_string(t: f64) -> Result<String, JsError> {
    let Some(parts) = split_utc(t) else {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid time value"));
    };
    Ok(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year_iso(parts.year),
        parts.month,
        parts.day,
        parts.hour,
        parts.min,
        parts.sec,
        parts.ms
    ))
}
/// Formats `t` like `Date.prototype.toUTCString` (UTC calendar fields).
pub fn to_utc_string(t: f64) -> String {
    let Some(parts) = split_utc(t) else {
        return "Invalid Date".to_owned();
    };
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[parts.week_day as usize],
        parts.day,
        MONTH_NAMES[(parts.month - 1) as usize],
        year_utc(parts.year),
        parts.hour,
        parts.min,
        parts.sec
    )
}
/// Formats `t` like `Date.prototype.toDateString` (UTC calendar fields).
pub fn to_date_string(t: f64) -> String {
    let Some(parts) = split_utc(t) else {
        return "Invalid Date".to_owned();
    };
    format!(
        "{} {} {:02} {}",
        WEEKDAYS[parts.week_day as usize],
        MONTH_NAMES[(parts.month - 1) as usize],
        parts.day,
        year_utc(parts.year)
    )
}
/// Formats the local time `t` like `Date.prototype.toTimeString`. The host tells only the offset
/// of its time zone, and the specification lets the name be left out.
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
    format!(
        "{:02}:{:02}:{:02} GMT{sign}{:02}{:02}{zone}",
        parts.hour,
        parts.min,
        parts.sec,
        minutes / 60,
        minutes % 60
    )
}
fn parse_digits(bytes: &[u8], pos: usize, min: usize, max: usize) -> Option<(u32, usize)> {
    let mut index = pos;
    let mut value = 0u32;
    let mut count = 0usize;
    while index < bytes.len() && count < max && bytes[index].is_ascii_digit() {
        value = value * 10 + u32::from(bytes[index] - b'0');
        index += 1;
        count += 1;
    }
    if count < min {
        return None;
    }
    Some((value, index))
}
fn parse_iso_year(bytes: &[u8]) -> Option<(i64, usize)> {
    let first = *bytes.first()?;
    if first == b'+' || first == b'-' {
        let (value, next) = parse_digits(bytes, 1, 6, 6)?;
        if first == b'-' && value == 0 {
            return None;
        }
        let signed = if first == b'-' {
            -i64::from(value)
        } else {
            i64::from(value)
        };
        return Some((signed, next));
    }
    let (value, next) = parse_digits(bytes, 0, 4, 4)?;
    Some((i64::from(value), next))
}
fn parse_iso_offset(bytes: &[u8], pos: usize) -> Option<(f64, usize)> {
    let sign = if bytes[pos] == b'-' { -1.0 } else { 1.0 };
    let (hours, after_hours) = parse_digits(bytes, pos + 1, 2, 2)?;
    if hours > 23 {
        return None;
    }
    let minutes;
    let next;
    if bytes.get(after_hours) == Some(&b':') {
        let (value, end) = parse_digits(bytes, after_hours + 1, 2, 2)?;
        minutes = value;
        next = end;
    } else {
        let (value, end) = parse_digits(bytes, after_hours, 2, 2)?;
        minutes = value;
        next = end;
    }
    if minutes > 59 {
        return None;
    }
    let total = f64::from(hours * 60 + minutes) * MS_PER_MINUTE;
    Some((sign * total, next))
}
/// A parsed date string before the local time zone offset is applied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParsedDate {
    local_ms: f64,
    explicit_offset_ms: Option<f64>,
}
impl ParsedDate {
    /// True when the text supplied its own offset or zone name.
    pub(crate) fn has_explicit_offset(&self) -> bool {
        self.explicit_offset_ms.is_some()
    }
    /// Applies `local_tz_offset_ms` when the text has no explicit offset, then clips the time.
    pub(crate) fn resolve(&self, local_tz_offset_ms: i32) -> f64 {
        let offset = self
            .explicit_offset_ms
            .unwrap_or_else(|| f64::from(local_tz_offset_ms));
        time_clip(self.local_ms - offset)
    }
}
fn build_iso_time(
    year: i64,
    month: u32,
    day: u32,
    time: (u32, u32, u32, u32),
    explicit_offset_ms: Option<f64>,
) -> Option<ParsedDate> {
    let day_number = make_day(year as f64, f64::from(month - 1), f64::from(day));
    let time_ms = make_time(
        f64::from(time.0),
        f64::from(time.1),
        f64::from(time.2),
        f64::from(time.3),
    );
    Some(ParsedDate {
        local_ms: make_date(day_number, time_ms),
        explicit_offset_ms,
    })
}
fn parse_iso_time_fields(bytes: &[u8], mut pos: usize) -> Option<((u32, u32, u32, u32), usize)> {
    let (hour, next) = parse_digits(bytes, pos, 2, 2)?;
    if hour > 24 || bytes.get(next) != Some(&b':') {
        return None;
    }
    pos = next + 1;
    let (minute, next) = parse_digits(bytes, pos, 2, 2)?;
    if minute > 59 {
        return None;
    }
    pos = next;
    let mut second = 0u32;
    let mut millis = 0u32;
    if bytes.get(pos) == Some(&b':') {
        let (value, next) = parse_digits(bytes, pos + 1, 2, 2)?;
        if value > 59 {
            return None;
        }
        second = value;
        pos = next;
    }
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let length = pos - start;
        if length == 0 {
            return None;
        }
        millis = fractional_millis(&bytes[start..pos]);
    }
    Some(((hour, minute, second, millis), pos))
}
fn fractional_millis(digits: &[u8]) -> u32 {
    let mut value = 0u32;
    for index in 0..3 {
        value *= 10;
        if let Some(&digit) = digits.get(index) {
            value += u32::from(digit - b'0');
        }
    }
    value
}
fn parse_iso(input: &str) -> Option<ParsedDate> {
    let bytes = input.as_bytes();
    let (year, mut pos) = parse_iso_year(bytes)?;
    if pos == bytes.len() {
        return build_iso_time(year, 1, 1, (0, 0, 0, 0), Some(0.0));
    }
    if bytes[pos] != b'-' {
        return None;
    }
    pos += 1;
    let (month, next) = parse_digits(bytes, pos, 2, 2)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    pos = next;
    if pos == bytes.len() {
        return build_iso_time(year, month, 1, (0, 0, 0, 0), Some(0.0));
    }
    if bytes[pos] != b'-' {
        return None;
    }
    pos += 1;
    let (day, next) = parse_digits(bytes, pos, 2, 2)?;
    if day == 0 || day > 31 {
        return None;
    }
    pos = next;
    if pos == bytes.len() {
        return build_iso_time(year, month, day, (0, 0, 0, 0), Some(0.0));
    }
    if !matches!(bytes[pos], b'T' | b't' | b' ') {
        return None;
    }
    let (time, next) = parse_iso_time_fields(bytes, pos + 1)?;
    pos = next;
    if time.0 == 24 && (time.1 != 0 || time.2 != 0 || time.3 != 0) {
        return None;
    }
    let explicit_offset_ms = match bytes.get(pos) {
        None => None,
        Some(b'Z' | b'z') => {
            pos += 1;
            if pos != bytes.len() {
                return None;
            }
            Some(0.0)
        }
        Some(b'+' | b'-') => {
            let (offset, next) = parse_iso_offset(bytes, pos)?;
            if next != bytes.len() {
                return None;
            }
            Some(offset)
        }
        Some(_) => return None,
    };
    build_iso_time(year, month, day, time, explicit_offset_ms)
}
fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    for character in input.chars() {
        if character == '(' {
            if depth == 0 {
                out.push(' ');
            }
            depth += 1;
            continue;
        }
        if character == ')' {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth > 0 {
            continue;
        }
        if character == ',' {
            out.push(' ');
        } else {
            out.push(character);
        }
    }
    out
}
fn month_index(token: &str) -> Option<u32> {
    const FULL: &str = concat!(
        "january|february|march|april|may|june|july|august|september|",
        "october|november|december"
    );
    for (index, name) in FULL.split('|').enumerate() {
        if token.eq_ignore_ascii_case(name) || token.eq_ignore_ascii_case(&name[..3]) {
            return Some(index as u32 + 1);
        }
    }
    token.eq_ignore_ascii_case("sept").then_some(9)
}
fn is_weekday_name(token: &str) -> bool {
    const NAMES: &str = concat!(
        "sun|sunday|mon|monday|tue|tues|tuesday|wed|wednesday|",
        "thu|thur|thurs|thursday|fri|friday|sat|saturday"
    );
    let mut names = NAMES.split('|');
    names.any(|name| token.eq_ignore_ascii_case(name))
}
fn named_zone(token: &str) -> Option<i32> {
    if token.len() > 4 || !token.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    match token.to_ascii_uppercase().as_str() {
        "UT" | "UTC" | "GMT" | "Z" => Some(0),
        "EST" => Some(-300),
        "EDT" => Some(-240),
        "CST" => Some(-360),
        "CDT" => Some(-300),
        "MST" => Some(-420),
        "MDT" => Some(-360),
        "PST" => Some(-480),
        "PDT" => Some(-420),
        _ => None,
    }
}
fn strip_prefix_ignore_case<'a>(token: &'a str, prefix: &str) -> Option<&'a str> {
    let head = token.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&token[prefix.len()..])
    } else {
        None
    }
}
fn parse_offset_rest(rest: &str, sign: i32) -> Option<i32> {
    if let Some((hours, minutes)) = rest.split_once(':') {
        let h = parse_two_digit_or_one(hours)?;
        let m = parse_two_digit_or_one(minutes)?;
        if h > 23 || m > 59 {
            return None;
        }
        return Some(sign * (h as i32 * 60 + m as i32));
    }
    if rest.len() == 2 && rest.bytes().all(|b| b.is_ascii_digit()) {
        let h = rest.parse::<u32>().ok()?;
        if h > 23 {
            return None;
        }
        return Some(sign * (h as i32 * 60));
    }
    if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
        let h = rest[..2].parse::<u32>().ok()?;
        let m = rest[2..].parse::<u32>().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        return Some(sign * (h as i32 * 60 + m as i32));
    }
    None
}
fn parse_two_digit_or_one(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}
fn parse_offset_token(token: &str) -> Option<i32> {
    let first = *token.as_bytes().first()?;
    let sign = match first {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    parse_offset_rest(&token[1..], sign)
}
#[derive(Default)]
struct LegacyFields {
    month: Option<u32>,
    day: Option<u32>,
    year: Option<i64>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    millis: Option<u32>,
    offset_min: Option<i32>,
    ampm: Option<bool>,
    numbers: Vec<(u32, usize)>,
    saw_date: bool,
    saw_number: bool,
}
fn process_time_token(token: &str, fields: &mut LegacyFields) -> bool {
    let split = token
        .char_indices()
        .find(|(index, c)| *index > 0 && (*c == '+' || *c == '-'));
    let (time_part, zone_part) = match split {
        Some((index, _)) => token.split_at(index),
        None => (token, ""),
    };
    let time_part = match time_part.strip_suffix(['Z', 'z']) {
        Some(stripped) => {
            if fields.offset_min.is_none() {
                fields.offset_min = Some(0);
            }
            stripped
        }
        None => time_part,
    };
    let mut pieces = time_part.split(':');
    let hour = parse_two_digit_or_one(pieces.next().unwrap_or(""));
    let minute = parse_two_digit_or_one(pieces.next().unwrap_or(""));
    let (Some(hour), Some(minute)) = (hour, minute) else {
        return false;
    };
    if hour > 24 || minute > 59 {
        return false;
    }
    let mut second = 0u32;
    let mut millis = 0u32;
    if let Some(piece) = pieces.next() {
        let (whole, fraction) = match piece.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (piece, None),
        };
        let Some(value) = parse_two_digit_or_one(whole) else {
            return false;
        };
        if value > 59 {
            return false;
        }
        second = value;
        if let Some(fraction) = fraction {
            let valid = !fraction.is_empty()
                && fraction.len() <= 9
                && fraction.bytes().all(|b| b.is_ascii_digit());
            if !valid {
                return false;
            }
            millis = fractional_millis(fraction.as_bytes());
        }
    }
    if pieces.next().is_some() {
        return false;
    }
    if !zone_part.is_empty() {
        let Some(offset) = parse_offset_token(zone_part) else {
            return false;
        };
        fields.offset_min = Some(offset);
    }
    fields.hour = Some(hour);
    fields.minute = Some(minute);
    fields.second = Some(second);
    fields.millis = Some(millis);
    true
}
fn classify_numeric_part(part: &str) -> Option<(u32, usize)> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((part.parse::<u32>().ok()?, part.len()))
}
fn classify_date_part(part: &str, index: usize) -> Option<(i64, usize)> {
    if index == 0
        && let Some(rest) = part.strip_prefix('+').or_else(|| part.strip_prefix('-'))
        && (4..=6).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        let value = rest.parse::<i64>().ok()?;
        let signed = if part.starts_with('-') { -value } else { value };
        return Some((signed, rest.len()));
    }
    classify_numeric_part(part).map(|(value, len)| (i64::from(value), len))
}
fn parse_legacy_date_token(token: &str, fields: &mut LegacyFields) -> bool {
    if let Some(rest) = token.strip_prefix("-000000-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() == 3 {
            return parse_legacy_date_token(rest, fields);
        }
        let Some((month, month_len)) = classify_numeric_part(parts[0]) else {
            return false;
        };
        let day = if parts.len() == 2 {
            let Some((day, _)) = classify_numeric_part(parts[1]) else {
                return false;
            };
            day
        } else if parts.len() == 1 {
            1
        } else {
            return false;
        };
        let _ = month_len;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return false;
        }
        fields.month = Some(month);
        fields.day = Some(day);
        fields.saw_date = true;
        return true;
    }
    let separator = if token.contains('/') { '/' } else { '-' };
    let parts: Vec<&str> = token.split(separator).collect();
    if parts.len() != 3 {
        return false;
    }
    if let Some(month_pos) = parts.iter().position(|part| month_index(part).is_some()) {
        return assign_named_month_parts(&parts, month_pos, fields);
    }
    let mut nums = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let Some(entry) = classify_date_part(part, index) else {
            return false;
        };
        nums.push(entry);
    }
    let looks_year = |value: i64, len: usize| len == 4 || value > 31;
    let (month, day, year) = if looks_year(nums[0].0, nums[0].1) {
        (nums[1].0, nums[2].0, nums[0].0)
    } else {
        (nums[0].0, nums[1].0, nums[2].0)
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    fields.month = Some(month as u32);
    fields.day = Some(day as u32);
    fields.year = Some(year);
    fields.saw_date = true;
    true
}
fn assign_named_month_parts(parts: &[&str], month_pos: usize, fields: &mut LegacyFields) -> bool {
    let Some(month) = month_index(parts[month_pos]) else {
        return false;
    };
    let others: Vec<&str> = parts
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != month_pos)
        .map(|(_, part)| *part)
        .collect();
    let Some((first, first_len)) = classify_numeric_part(others[0]) else {
        return false;
    };
    let Some((second, _)) = classify_numeric_part(others[1]) else {
        return false;
    };
    let (day, year) = if first_len == 4 || first > 31 || month_pos == 2 {
        (second, first as i64)
    } else {
        (first, second as i64)
    };
    if day == 0 || day > 31 {
        return false;
    }
    fields.month = Some(month);
    fields.day = Some(day);
    fields.year = Some(year);
    fields.saw_date = true;
    true
}
fn process_zone_token(token: &str, fields: &mut LegacyFields) -> bool {
    if let Some(rest) = strip_prefix_ignore_case(token, "gmt")
        .or_else(|| strip_prefix_ignore_case(token, "utc"))
        .or_else(|| strip_prefix_ignore_case(token, "ut"))
    {
        if rest.is_empty() {
            fields.offset_min = Some(0);
            return true;
        }
        let Some(offset) = parse_offset_token(rest) else {
            return false;
        };
        fields.offset_min = Some(offset);
        return true;
    }
    if let Some(offset) = named_zone(token) {
        fields.offset_min = Some(offset);
        return true;
    }
    false
}
fn process_token(token: &str, fields: &mut LegacyFields) -> bool {
    if token.contains(':') {
        return process_time_token(token, fields);
    }
    if token.starts_with('+') || token.starts_with('-') {
        if token.matches('-').count() >= 2 {
            return parse_legacy_date_token(token, fields);
        }
        let Some(offset) = parse_offset_token(token) else {
            return false;
        };
        fields.offset_min = Some(offset);
        return true;
    }
    if let Some(month) = month_index(token) {
        fields.month = Some(month);
        fields.saw_date = true;
        return true;
    }
    if is_weekday_name(token) {
        return true;
    }
    if token.eq_ignore_ascii_case("am") {
        fields.ampm = Some(false);
        return true;
    }
    if token.eq_ignore_ascii_case("pm") {
        fields.ampm = Some(true);
        return true;
    }
    if process_zone_token(token, fields) {
        return true;
    }
    if token.contains('/') || token.contains('-') {
        return parse_legacy_date_token(token, fields);
    }
    if let Some((value, len)) = classify_numeric_part(token) {
        fields.numbers.push((value, len));
        fields.saw_date = true;
        return true;
    }
    false
}
fn apply_standalone_numbers(fields: &mut LegacyFields) {
    if fields.numbers.is_empty() {
        return;
    }
    if fields.month.is_none() && fields.year.is_none() && fields.day.is_none() {
        if fields.numbers.len() == 1 {
            fields.year = Some(fields.numbers[0].0 as i64);
            fields.month = Some(1);
            fields.day = Some(1);
        }
        return;
    }
    if fields.month.is_none() {
        return;
    }
    if fields.day.is_none() && fields.year.is_none() {
        let (first, first_len) = fields.numbers[0];
        if fields.numbers.len() >= 2 {
            let (second, _) = fields.numbers[1];
            if first_len == 4 || first > 31 {
                fields.year = Some(first as i64);
                fields.day = Some(second);
            } else {
                fields.day = Some(first);
                fields.year = Some(second as i64);
            }
        } else if first_len == 4 || first > 31 {
            fields.year = Some(first as i64);
            fields.day = Some(1);
        } else {
            fields.day = Some(first);
            fields.year = Some(2001);
        }
    }
}
fn apply_ampm(fields: &LegacyFields, hour: u32) -> Option<u32> {
    match fields.ampm {
        None => Some(hour),
        Some(true) if hour <= 12 => Some(if hour == 12 { 12 } else { hour + 12 }),
        Some(false) if hour <= 12 => Some(if hour == 12 { 0 } else { hour }),
        Some(_) => None,
    }
}
fn normalize_year(year: i64) -> i64 {
    if (0..=49).contains(&year) {
        year + 2000
    } else if (50..=99).contains(&year) {
        year + 1900
    } else {
        year
    }
}
fn legacy_result(fields: LegacyFields) -> Option<ParsedDate> {
    let hour = apply_ampm(&fields, fields.hour.unwrap_or(0))?;
    let minute = fields.minute.unwrap_or(0);
    let second = fields.second.unwrap_or(0);
    let millis = fields.millis.unwrap_or(0);
    if hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    let year = normalize_year(fields.year.unwrap_or(2001));
    let month = fields.month.unwrap_or(1);
    let day = fields.day.unwrap_or(1);
    if !(1..=12).contains(&month) || day == 0 || day > 31 {
        return None;
    }
    let local = make_date(
        make_day(year as f64, f64::from(month - 1), f64::from(day)),
        make_time(
            f64::from(hour),
            f64::from(minute),
            f64::from(second),
            f64::from(millis),
        ),
    );
    Some(ParsedDate {
        local_ms: local,
        explicit_offset_ms: fields
            .offset_min
            .map(|minutes| f64::from(minutes) * MS_PER_MINUTE),
    })
}
fn parse_legacy(input: &str) -> Option<ParsedDate> {
    let stripped = strip_comments(input);
    let mut fields = LegacyFields::default();
    for token in stripped.split(|c: char| c.is_ascii_whitespace()) {
        if token.is_empty() {
            continue;
        }
        if !process_token(token, &mut fields) {
            if token.bytes().all(|byte| byte.is_ascii_alphabetic()) && !fields.saw_number {
                continue;
            }
            return None;
        }
        if token.bytes().any(|byte| byte.is_ascii_digit()) {
            fields.saw_number = true;
        }
    }
    if !fields.saw_date {
        return None;
    }
    if fields.month.is_some()
        && fields.day.is_some()
        && fields.year.is_some()
        && !fields.numbers.is_empty()
    {
        return None;
    }
    apply_standalone_numbers(&mut fields);
    legacy_result(fields)
}
/// Parses an ECMAScript date string without resolving its local time zone offset.
pub(crate) fn parse_date_parts(input: &str) -> Option<ParsedDate> {
    let trimmed = input.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return None;
    }
    match parse_iso(trimmed) {
        Some(parsed) => Some(parsed),
        None => parse_legacy(trimmed),
    }
}
/// Parses an ECMAScript date string, treating zone-less times as UTC.
pub fn parse_date(input: &str) -> f64 {
    parse_date_with_offset(input, 0)
}
/// Parses an ECMAScript date string, treating zone-less times as local time with `offset_ms`.
pub fn parse_date_with_offset(input: &str, local_tz_offset_ms: i32) -> f64 {
    parse_date_parts(input).map_or(f64::NAN, |parsed| parsed.resolve(local_tz_offset_ms))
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
    #[test]
    fn parsed_date_parts_resolve_offsets_once() {
        let zoned = parse_date_parts("2019-01-01T00:00:00Z").expect("zoned");
        assert!(zoned.has_explicit_offset());
        assert_eq!(zoned.resolve(3_600_000), 1_546_300_800_000.0);
        let offset = parse_date_parts("2019-01-01T00:00:00+02:00").expect("offset");
        assert!(offset.has_explicit_offset());
        assert_eq!(offset.resolve(-19_800_000), 1_546_293_600_000.0);
        let date_only = parse_date_parts("2019-01-01").expect("date only");
        assert!(date_only.has_explicit_offset());
        assert_eq!(date_only.resolve(3_600_000), 1_546_300_800_000.0);
        let local = parse_date_parts("2019-01-01T00:00:00").expect("local");
        assert!(!local.has_explicit_offset());
        assert_eq!(local.resolve(3_600_000), 1_546_297_200_000.0);
        assert_eq!(local.resolve(0), 1_546_300_800_000.0);
        let legacy = parse_date_parts("December 17, 1995 03:24:00").expect("legacy");
        assert!(!legacy.has_explicit_offset());
        assert_eq!(legacy.resolve(3_600_000), 819_167_040_000.0);
        assert_eq!(legacy.resolve(0), 819_170_640_000.0);
        let legacy_zone = parse_date_parts("09 Feb 1994 22:23:32 EST").expect("legacy zone");
        assert!(legacy_zone.has_explicit_offset());
        assert_eq!(legacy_zone.resolve(3_600_000), 760_850_612_000.0);
        assert!(parse_date_parts("").is_none());
    }
    #[test]
    fn hour_24_needs_zero_subfields() {
        assert_eq!(parse_date("2000-01-01T24:00:00Z"), 946_771_200_000.0); assert_eq!(parse_date("Jan 1 2000 24:00:00"), 946_771_200_000.0);
        assert!(parse_date("2000-01-01T24:00:01Z").is_nan()); assert!(parse_date("2000-01-01T24:00:00.001Z").is_nan()); assert!(parse_date("Jan 1 2000 24:01").is_nan());
    }
}
