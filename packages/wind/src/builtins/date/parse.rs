// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 ISO-8601 and RFC-2822 date string parsing.

#[cfg(not(any(feature = "local-date-parse", feature = "host-delegation")))]
compile_error!("Date parsing needs local-date-parse or host-delegation");

#[cfg(feature = "local-date-parse")]
use super::super::date_math::{MS_PER_MINUTE, make_date, make_day, make_time, time_clip};

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_digits(bytes: &[u8], pos: usize, count: usize) -> Option<(u32, usize)> {
    let digits = bytes.get(pos..pos + count)?;
    if !digits.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = digits
        .iter()
        .fold(0u32, |value, &byte| value * 10 + u32::from(byte - b'0'));
    Some((value, pos + count))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_iso_year(bytes: &[u8]) -> Option<(i64, usize)> {
    let first = *bytes.first()?;
    if first != b'+' && first != b'-' {
        return parse_digits(bytes, 0, 4).map(|(value, next)| (i64::from(value), next));
    }
    let (value, next) = parse_digits(bytes, 1, 6)?;
    if first == b'-' && value == 0 {
        return None;
    }
    let signed = if first == b'-' {
        -i64::from(value)
    } else {
        i64::from(value)
    };
    Some((signed, next))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_iso_offset(bytes: &[u8], pos: usize) -> Option<(f64, usize)> {
    let sign = if bytes[pos] == b'-' { -1.0 } else { 1.0 };
    let (hours, after_hours) = parse_digits(bytes, pos + 1, 2)?;
    if hours > 23 {
        return None;
    }
    let minutes_at = after_hours + usize::from(bytes.get(after_hours) == Some(&b':'));
    let (minutes, next) = parse_digits(bytes, minutes_at, 2)?;
    if minutes > 59 {
        return None;
    }
    let total = f64::from(hours * 60 + minutes) * MS_PER_MINUTE;
    Some((sign * total, next))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn make_time_value(
    year: i64,
    month: u32,
    day: u32,
    time: (u32, u32, u32, u32),
    offset_ms: f64,
) -> f64 {
    let day_number = make_day(year as f64, f64::from(month - 1), f64::from(day));
    let time_ms = make_time(
        f64::from(time.0),
        f64::from(time.1),
        f64::from(time.2),
        f64::from(time.3),
    );
    time_clip(make_date(day_number, time_ms) - offset_ms)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_iso_time_fields(bytes: &[u8], mut pos: usize) -> Option<((u32, u32, u32, u32), usize)> {
    let (hour, next) = parse_digits(bytes, pos, 2)?;
    if hour > 24 || bytes.get(next) != Some(&b':') {
        return None;
    }
    let (minute, next) = parse_digits(bytes, next + 1, 2)?;
    if minute > 59 {
        return None;
    }
    pos = next;
    let mut second = 0u32;
    let mut millis = 0u32;
    if bytes.get(pos) == Some(&b':') {
        let (value, next) = parse_digits(bytes, pos + 1, 2)?;
        if value > 59 {
            return None;
        }
        second = value;
        pos = next;
    }
    if bytes.get(pos) == Some(&b'.') {
        let start = pos + 1;
        let digits = bytes.get(start..)?;
        let length = digits
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if length == 0 {
            return None;
        }
        millis = fractional_millis(&digits[..length]);
        pos = start + length;
    }
    Some(((hour, minute, second, millis), pos))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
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

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_iso(input: &str, local_offset_ms: i32) -> Option<f64> {
    let bytes = input.as_bytes();
    let (year, mut pos) = parse_iso_year(bytes)?;
    let mut fields = [1u32, 1u32];
    for (index, max) in [12, 31].into_iter().enumerate() {
        if pos == bytes.len() {
            break;
        }
        if bytes[pos] != b'-' {
            return None;
        }
        let (value, next) = parse_digits(bytes, pos + 1, 2)?;
        if value == 0 || value > max {
            return None;
        }
        fields[index] = value;
        pos = next;
    }
    if pos == bytes.len() {
        return Some(make_time_value(
            year,
            fields[0],
            fields[1],
            (0, 0, 0, 0),
            0.0,
        ));
    }
    if !matches!(bytes[pos], b'T' | b't' | b' ') {
        return None;
    }
    let (time, pos) = parse_iso_time_fields(bytes, pos + 1)?;
    if time.0 == 24 && (time.1 != 0 || time.2 != 0 || time.3 != 0) {
        return None;
    }
    let offset = match bytes.get(pos) {
        None => f64::from(local_offset_ms),
        Some(b'Z' | b'z') if pos + 1 == bytes.len() => 0.0,
        Some(b'+' | b'-') => {
            let (offset, next) = parse_iso_offset(bytes, pos)?;
            if next != bytes.len() {
                return None;
            }
            offset
        }
        Some(_) => return None,
    };
    Some(make_time_value(year, fields[0], fields[1], time, offset))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    for character in input.chars() {
        if character == '(' {
            if depth == 0 {
                out.push(' ');
            }
            depth += 1;
        } else if character == ')' {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            out.push(if character == ',' { ' ' } else { character });
        }
    }
    out
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn month_index(token: &str) -> Option<u32> {
    const FULL: &str = concat!(
        "january|february|march|april|may|june|july|august|september|",
        "october|november|december"
    );
    FULL.split('|')
        .position(|name| token.eq_ignore_ascii_case(name) || token.eq_ignore_ascii_case(&name[..3]))
        .map(|index| index as u32 + 1)
        .or_else(|| token.eq_ignore_ascii_case("sept").then_some(9))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn is_weekday_name(token: &str) -> bool {
    const NAMES: &str = concat!(
        "sun|sunday|mon|monday|tue|tues|tuesday|wed|wednesday|",
        "thu|thur|thurs|thursday|fri|friday|sat|saturday"
    );
    NAMES
        .split('|')
        .any(|name| token.eq_ignore_ascii_case(name))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn named_zone(token: &str) -> Option<i32> {
    const ZONES: [(&str, i32); 9] = [
        ("Z", 0),
        ("EST", -300),
        ("EDT", -240),
        ("CST", -360),
        ("CDT", -300),
        ("MST", -420),
        ("MDT", -360),
        ("PST", -480),
        ("PDT", -420),
    ];
    ZONES
        .iter()
        .find_map(|&(name, offset)| token.eq_ignore_ascii_case(name).then_some(offset))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_two_digit_or_one(text: &str) -> Option<u32> {
    (text.len() <= 2 && all_digits(text)).then(|| text.parse::<u32>().ok())?
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_offset_token(token: &str) -> Option<i32> {
    let sign = match *token.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &token[1..];
    let (h, m) = match rest.split_once(':') {
        Some((h, m)) => (h, Some(m)),
        None if rest.len() == 2 => (rest, None),
        None if rest.len() == 4 && rest.is_ascii() => (&rest[..2], Some(&rest[2..])),
        None => return None,
    };
    let hours = parse_two_digit_or_one(h)?;
    let minutes = m.map_or(Some(0), parse_two_digit_or_one)?;
    (hours <= 23 && minutes <= 59).then_some(sign * (hours as i32 * 60 + minutes as i32))
}

#[cfg(feature = "local-date-parse")]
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

#[cfg(feature = "local-date-parse")]
impl LegacyFields {
    #[optimize(size)]
    fn set_date(&mut self, month: i64, day: i64, year: Option<i64>) -> Option<()> {
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        self.month = Some(month as u32);
        self.day = Some(day as u32);
        if let Some(year) = year {
            self.year = Some(year);
        }
        self.saw_date = true;
        Some(())
    }
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_time_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    let (time_part, zone_part) = token
        .char_indices()
        .skip(1)
        .find(|(_, c)| matches!(c, '+' | '-'))
        .map_or((token, ""), |(index, _)| token.split_at(index));
    let time_part = time_part
        .strip_suffix(['Z', 'z'])
        .map_or(time_part, |stripped| {
            fields.offset_min.get_or_insert(0);
            stripped
        });
    let mut pieces = time_part.split(':');
    let hour = pieces.next().and_then(parse_two_digit_or_one)?;
    let minute = pieces.next().and_then(parse_two_digit_or_one)?;
    let (second, millis) = match pieces.next() {
        None => (0, 0),
        Some(piece) => {
            let (whole, fraction) = piece
                .split_once('.')
                .map_or((piece, None), |(whole, fraction)| (whole, Some(fraction)));
            let second = parse_two_digit_or_one(whole)?;
            let millis = fraction.map_or(Some(0), |fraction| {
                (fraction.len() <= 9 && all_digits(fraction))
                    .then(|| fractional_millis(fraction.as_bytes()))
            })?;
            (second, millis)
        }
    };
    if pieces.next().is_some() || hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    if !zone_part.is_empty() {
        fields.offset_min = Some(parse_offset_token(zone_part)?);
    }
    fields.hour = Some(hour);
    fields.minute = Some(minute);
    fields.second = Some(second);
    fields.millis = Some(millis);
    Some(())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn classify_numeric_part(part: &str) -> Option<(u32, usize)> {
    let value = part.parse::<u32>().ok().filter(|_| all_digits(part))?;
    Some((value, part.len()))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn classify_date_part(part: &str, index: usize) -> Option<(i64, usize)> {
    if index == 0
        && let Some(rest) = part.strip_prefix('+').or_else(|| part.strip_prefix('-'))
        && (4..=6).contains(&rest.len())
        && all_digits(rest)
        && let Some(value) = rest.parse::<u32>().ok()
    {
        let signed = i64::from(value) * if part.starts_with('-') { -1 } else { 1 };
        return Some((signed, rest.len()));
    }
    classify_numeric_part(part).map(|(value, len)| (i64::from(value), len))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_legacy_date_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    if let Some(rest) = token.strip_prefix("-000000-") {
        let mut pieces = rest.split('-');
        let first = pieces.next().unwrap_or("");
        let second = pieces.next();
        let third = pieces.next();
        if pieces.next().is_some() {
            return None;
        }
        if third.is_some() {
            return parse_legacy_date_token(rest, fields);
        }
        let (month, _) = classify_numeric_part(first)?;
        let day = match second {
            None => 1,
            Some(part) => classify_numeric_part(part)?.0,
        };
        return fields.set_date(i64::from(month), i64::from(day), None);
    }
    let separator = if token.contains('/') { '/' } else { '-' };
    let mut split = token.split(separator);
    let parts = match (split.next(), split.next(), split.next(), split.next()) {
        (Some(first), Some(second), Some(third), None) => [first, second, third],
        _ => return None,
    };
    if let Some(month_pos) = parts.iter().position(|part| month_index(part).is_some()) {
        let month = month_index(parts[month_pos])?;
        let (first_part, second_part) = match month_pos {
            0 => (parts[1], parts[2]),
            1 => (parts[0], parts[2]),
            _ => (parts[0], parts[1]),
        };
        let (first, first_len) = classify_numeric_part(first_part)?;
        let (second, _) = classify_numeric_part(second_part)?;
        let (day, year) = if first_len == 4 || first > 31 || month_pos == 2 {
            (second, i64::from(first))
        } else {
            (first, i64::from(second))
        };
        return fields.set_date(i64::from(month), i64::from(day), Some(year));
    }
    let mut nums = [(0i64, 0usize); 3];
    for (index, part) in parts.iter().enumerate() {
        nums[index] = classify_date_part(part, index)?;
    }
    let (month, day, year) = if nums[0].1 == 4 || nums[0].0 > 31 {
        (nums[1].0, nums[2].0, nums[0].0)
    } else {
        (nums[0].0, nums[1].0, nums[2].0)
    };
    fields.set_date(month, day, Some(year))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_zone_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    for prefix in ["gmt", "utc", "ut"] {
        if let Some(rest) = token
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &token[prefix.len()..])
        {
            fields.offset_min = Some(if rest.is_empty() {
                0
            } else {
                parse_offset_token(rest)?
            });
            return Some(());
        }
    }
    fields.offset_min = Some(named_zone(token)?);
    Some(())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    if token.contains(':') {
        return process_time_token(token, fields);
    }
    if matches!(token.as_bytes().first(), Some(b'+' | b'-')) {
        if token.matches('-').count() >= 2 {
            return parse_legacy_date_token(token, fields);
        }
        fields.offset_min = Some(parse_offset_token(token)?);
        return Some(());
    }
    if let Some(month) = month_index(token) {
        fields.month = Some(month);
        fields.saw_date = true;
        return Some(());
    }
    if is_weekday_name(token) {
        return Some(());
    }
    if token.eq_ignore_ascii_case("am") || token.eq_ignore_ascii_case("pm") {
        fields.ampm = Some(token.eq_ignore_ascii_case("pm"));
        return Some(());
    }
    if process_zone_token(token, fields).is_some() {
        return Some(());
    }
    if token.contains('/') || token.contains('-') {
        return parse_legacy_date_token(token, fields);
    }
    let (value, len) = classify_numeric_part(token)?;
    fields.numbers.push((value, len));
    fields.saw_date = true;
    Some(())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn apply_standalone_numbers(fields: &mut LegacyFields) {
    if fields.numbers.is_empty() {
        return;
    }
    let (first, first_len) = fields.numbers[0];
    if fields.month.is_none() && fields.year.is_none() && fields.day.is_none() {
        if fields.numbers.len() == 1 {
            fields.year = Some(i64::from(first));
            fields.month = Some(1);
            fields.day = Some(1);
        }
        return;
    }
    if fields.month.is_none() || fields.day.is_some() || fields.year.is_some() {
        return;
    }
    let first_is_year = first_len == 4 || first > 31;
    let (year, day) = match fields.numbers.get(1) {
        Some(&(second, _)) if first_is_year => (i64::from(first), second),
        Some(&(second, _)) => (i64::from(second), first),
        None if first_is_year => (i64::from(first), 1),
        None => (2001, first),
    };
    fields.year = Some(year);
    fields.day = Some(day);
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn legacy_result(fields: LegacyFields, local_offset_ms: i32) -> Option<f64> {
    let raw_hour = fields.hour.unwrap_or(0);
    let hour = match fields.ampm {
        None => raw_hour,
        Some(true) if raw_hour <= 12 => raw_hour % 12 + 12,
        Some(false) if raw_hour <= 12 => raw_hour % 12,
        Some(_) => return None,
    };
    let minute = fields.minute.unwrap_or(0);
    let second = fields.second.unwrap_or(0);
    let millis = fields.millis.unwrap_or(0);
    if hour > 24
        || minute > 59
        || second > 59
        || (hour == 24 && (minute != 0 || second != 0 || millis != 0))
    {
        return None;
    }
    let year = match fields.year.unwrap_or(2001) {
        year @ 0..=49 => year + 2000,
        year @ 50..=99 => year + 1900,
        year => year,
    };
    let month = fields.month.unwrap_or(1);
    let day = fields.day.unwrap_or(1);
    if !(1..=12).contains(&month) || day == 0 || day > 31 {
        return None;
    }
    let offset = match fields.offset_min {
        Some(minutes) => f64::from(minutes) * MS_PER_MINUTE,
        None => f64::from(local_offset_ms),
    };
    Some(make_time_value(
        year,
        month,
        day,
        (hour, minute, second, millis),
        offset,
    ))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_legacy(input: &str, local_offset_ms: i32) -> Option<f64> {
    let stripped = strip_comments(input);
    let mut fields = LegacyFields::default();
    for token in stripped.split_ascii_whitespace() {
        let ignored = token.bytes().all(|byte| byte.is_ascii_alphabetic()) && !fields.saw_number;
        if process_token(token, &mut fields).is_none() && !ignored {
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
    legacy_result(fields, local_offset_ms)
}

/// Parses an ECMAScript date string, treating zone-less times as UTC.
#[cfg(feature = "local-date-parse")]
#[optimize(size)]
pub fn parse_date(input: &str) -> f64 {
    parse_date_with_offset(input, 0)
}

/// Parses an ECMAScript date string, treating zone-less times as local time with `offset_ms`.
#[cfg(feature = "local-date-parse")]
#[optimize(size)]
pub fn parse_date_with_offset(input: &str, local_tz_offset_ms: i32) -> f64 {
    let trimmed = input.trim_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return f64::NAN;
    }
    match parse_iso(trimmed, local_tz_offset_ms) {
        Some(value) => value,
        None => parse_legacy(trimmed, local_tz_offset_ms).unwrap_or(f64::NAN),
    }
}

/// Returns NaN when the local parser is disabled; the host parses dates instead.
#[cfg(not(feature = "local-date-parse"))]
#[optimize(size)]
pub fn parse_date(_input: &str) -> f64 {
    f64::NAN
}

/// Returns NaN when the local parser is disabled; the host parses dates instead.
#[cfg(not(feature = "local-date-parse"))]
#[optimize(size)]
pub fn parse_date_with_offset(_input: &str, _local_tz_offset_ms: i32) -> f64 {
    f64::NAN
}
