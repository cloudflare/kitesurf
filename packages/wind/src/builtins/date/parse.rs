// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 ISO-8601 and RFC-2822 date string parsing.

#[cfg(not(any(feature = "local-date-parse", feature = "host-delegation")))]
compile_error!("Date parsing needs local-date-parse or host-delegation");

#[cfg(feature = "local-date-parse")]
use super::super::date_math::{MS_PER_MINUTE, make_date, make_day, make_time, time_clip};

#[cfg(feature = "local-date-parse")]
#[inline]
fn parse_digits(bytes: &[u8], pos: usize, count: usize) -> Option<(u32, usize)> {
    let digits = bytes.get(pos..pos + count)?;
    let mut value = 0u32;
    for &byte in digits {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value * 10 + u32::from(digit);
    }
    Some((value, pos + count))
}

#[cfg(feature = "local-date-parse")]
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
#[inline]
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
#[inline]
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
const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn month_index(token: &str) -> Option<u32> {
    month_index_bytes(token.as_bytes())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn month_index_bytes(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 3 {
        return None;
    }
    let month = match (bytes[0] | 0x20, bytes[1] | 0x20, bytes[2] | 0x20) {
        (b'j', b'a', b'n') => 1u32,
        (b'f', b'e', b'b') => 2,
        (b'm', b'a', b'r') => 3,
        (b'a', b'p', b'r') => 4,
        (b'm', b'a', b'y') => 5,
        (b'j', b'u', b'n') => 6,
        (b'j', b'u', b'l') => 7,
        (b'a', b'u', b'g') => 8,
        (b's', b'e', b'p') => 9,
        (b'o', b'c', b't') => 10,
        (b'n', b'o', b'v') => 11,
        (b'd', b'e', b'c') => 12,
        _ => return None,
    };
    if bytes.len() == 3 {
        return Some(month);
    }
    if month == 9 && bytes.len() == 4 && bytes.eq_ignore_ascii_case(b"sept") {
        return Some(9);
    }
    let full = MONTH_NAMES[(month - 1) as usize];
    bytes.eq_ignore_ascii_case(full.as_bytes()).then_some(month)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn is_weekday_name(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    let weekday = match (bytes[0] | 0x20, bytes[1] | 0x20, bytes[2] | 0x20) {
        (b's', b'u', b'n') => 0usize,
        (b'm', b'o', b'n') => 1,
        (b't', b'u', b'e') => 2,
        (b'w', b'e', b'd') => 3,
        (b't', b'h', b'u') => 4,
        (b'f', b'r', b'i') => 5,
        (b's', b'a', b't') => 6,
        _ => return false,
    };
    if bytes.len() == 3 {
        return true;
    }
    const FULL: [&str; 7] = [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ];
    if bytes.eq_ignore_ascii_case(FULL[weekday].as_bytes()) {
        return true;
    }
    match weekday {
        2 => bytes.eq_ignore_ascii_case(b"tues"),
        4 => bytes.eq_ignore_ascii_case(b"thur") || bytes.eq_ignore_ascii_case(b"thurs"),
        _ => false,
    }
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
#[inline]
fn parse_two_digit_or_one(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 2 {
        return None;
    }
    let mut value = 0u32;
    for &byte in bytes {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value * 10 + u32::from(digit);
    }
    Some(value)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_offset_token(token: &str) -> Option<i32> {
    let bytes = token.as_bytes();
    let sign = match *bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &bytes[1..];
    let (h, m) = match rest.iter().position(|&byte| byte == b':') {
        Some(index) => (&rest[..index], Some(&rest[index + 1..])),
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
#[inline]
fn parse_time_bytes(time_part: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let mut pieces = time_part.split(|&byte| byte == b':');
    let hour = parse_two_digit_or_one(pieces.next()?)?;
    let minute = parse_two_digit_or_one(pieces.next()?)?;
    let (second, millis) = match pieces.next() {
        None => (0, 0),
        Some(piece) => {
            let (whole, fraction) = match piece.iter().position(|&byte| byte == b'.') {
                Some(index) => (&piece[..index], Some(&piece[index + 1..])),
                None => (piece, None),
            };
            let second = parse_two_digit_or_one(whole)?;
            let millis = match fraction {
                None => 0,
                Some(fraction)
                    if !fraction.is_empty()
                        && fraction.len() <= 9
                        && fraction.iter().all(|byte| byte.is_ascii_digit()) =>
                {
                    fractional_millis(fraction)
                }
                Some(_) => return None,
            };
            (second, millis)
        }
    };
    if pieces.next().is_some() || hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    Some((hour, minute, second, millis))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_time_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    let bytes = token.as_bytes();
    let search_start = token.chars().next().map_or(0, char::len_utf8);
    let zone_index = bytes[search_start..]
        .iter()
        .position(|&byte| byte == b'+' || byte == b'-')
        .map_or(bytes.len(), |offset| search_start + offset);
    let mut time_part = &bytes[..zone_index];
    let zone_part = &token[zone_index..];
    if matches!(time_part.last(), Some(b'Z' | b'z')) {
        fields.offset_min.get_or_insert(0);
        time_part = &time_part[..time_part.len() - 1];
    }
    let (hour, minute, second, millis) = parse_time_bytes(time_part)?;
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
#[inline]
fn parse_u32_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u32;
    for &byte in bytes {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(digit))?;
    }
    Some(value)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn classify_numeric_part(part: &str) -> Option<(u32, usize)> {
    classify_numeric_bytes(part.as_bytes())
}

#[cfg(feature = "local-date-parse")]
#[inline]
fn classify_numeric_bytes(bytes: &[u8]) -> Option<(u32, usize)> {
    parse_u32_digits(bytes).map(|value| (value, bytes.len()))
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn classify_date_bytes(bytes: &[u8], index: usize) -> Option<(i64, usize)> {
    if index == 0 && matches!(bytes.first(), Some(b'+' | b'-')) {
        let rest = &bytes[1..];
        if (4..=6).contains(&rest.len())
            && let Some(value) = parse_u32_digits(rest)
        {
            let signed = i64::from(value) * if bytes[0] == b'-' { -1 } else { 1 };
            return Some((signed, rest.len()));
        }
    }
    parse_u32_digits(bytes).map(|value| (i64::from(value), bytes.len()))
}

#[cfg(feature = "local-date-parse")]
#[inline]
fn split_three_bytes(bytes: &[u8], separator: u8) -> Option<[&[u8]; 3]> {
    let mut parts = [bytes; 3];
    let mut start = 0usize;
    let mut count = 0usize;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == separator {
            if count >= 3 {
                return None;
            }
            parts[count] = &bytes[start..index];
            count += 1;
            start = index + 1;
        }
    }
    if count != 2 {
        return None;
    }
    parts[2] = &bytes[start..];
    Some(parts)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn parse_legacy_date_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    const ZERO_YEAR_PREFIX: &[u8] = b"-000000-";
    let bytes = token.as_bytes();
    if let Some(rest_bytes) = bytes.strip_prefix(ZERO_YEAR_PREFIX) {
        let mut pieces = rest_bytes.split(|&byte| byte == b'-');
        let first = pieces.next().unwrap_or(&[]);
        let second = pieces.next();
        let third = pieces.next();
        if pieces.next().is_some() {
            return None;
        }
        if third.is_some() {
            let rest = &token[ZERO_YEAR_PREFIX.len()..];
            return parse_legacy_date_token(rest, fields);
        }
        let (month, _) = classify_numeric_bytes(first)?;
        let day = match second {
            None => 1,
            Some(part) => classify_numeric_bytes(part)?.0,
        };
        return fields.set_date(i64::from(month), i64::from(day), None);
    }
    let separator = if bytes.contains(&b'/') { b'/' } else { b'-' };
    let parts = split_three_bytes(bytes, separator)?;
    let mut month_match = None;
    for (index, part) in parts.iter().enumerate() {
        if let Some(month) = month_index_bytes(part) {
            month_match = Some((index, month));
            break;
        }
    }
    if let Some((month_pos, month)) = month_match {
        let (first_part, second_part) = match month_pos {
            0 => (parts[1], parts[2]),
            1 => (parts[0], parts[2]),
            _ => (parts[0], parts[1]),
        };
        let (first, first_len) = classify_numeric_bytes(first_part)?;
        let (second, _) = classify_numeric_bytes(second_part)?;
        let (day, year) = if first_len == 4 || first > 31 || month_pos == 2 {
            (second, i64::from(first))
        } else {
            (first, i64::from(second))
        };
        return fields.set_date(i64::from(month), i64::from(day), Some(year));
    }
    let mut nums = [(0i64, 0usize); 3];
    for (index, part) in parts.iter().enumerate() {
        nums[index] = classify_date_bytes(part, index)?;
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
fn zone_offset_minutes(token: &str) -> Option<i32> {
    for prefix in ["gmt", "utc", "ut"] {
        if let Some(rest) = token
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &token[prefix.len()..])
        {
            return if rest.is_empty() {
                Some(0)
            } else {
                parse_offset_token(rest)
            };
        }
    }
    named_zone(token)
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_zone_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    fields.offset_min = Some(zone_offset_minutes(token)?);
    Some(())
}

#[cfg(feature = "local-date-parse")]
#[optimize(size)]
fn process_token(token: &str, fields: &mut LegacyFields) -> Option<()> {
    let bytes = token.as_bytes();
    if bytes.contains(&b':') {
        return process_time_token(token, fields);
    }
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        if bytes.iter().filter(|&&byte| byte == b'-').take(2).count() == 2 {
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
    if bytes.contains(&b'/') || bytes.contains(&b'-') {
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
fn trim_ascii_whitespace(input: &str) -> &str {
    let bytes = input.as_bytes();
    let start = bytes
        .iter()
        .position(|&b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &input[start..end]
}

#[cfg(feature = "local-date-parse")]
fn parse_fast_date_token(token: &[u8]) -> Option<(u32, u32, u32)> {
    let separator = if token.contains(&b'/') { b'/' } else { b'-' };
    let parts = split_three_bytes(token, separator)?;
    let (first, first_len) = classify_numeric_bytes(parts[0])?;
    let (second, _) = classify_numeric_bytes(parts[1])?;
    let (third, _) = classify_numeric_bytes(parts[2])?;
    let (month, day, year) = if first_len == 4 || first > 31 {
        (second, third, first)
    } else {
        (first, second, third)
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((month, day, year))
}

#[cfg(feature = "local-date-parse")]
fn parse_fast_legacy(input: &str, local_offset_ms: i32) -> Option<f64> {
    let bytes = input.as_bytes();
    let date_end = bytes
        .iter()
        .position(|&byte| byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let (month, day, year) = parse_fast_date_token(&bytes[..date_end])?;
    let mut pos = date_end;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let time = if pos == bytes.len() {
        (0, 0, 0, 0)
    } else {
        let time_end = bytes[pos..]
            .iter()
            .position(|&byte| byte.is_ascii_whitespace())
            .map_or(bytes.len(), |offset| pos + offset);
        if time_end != bytes.len() {
            return None;
        }
        parse_time_bytes(&bytes[pos..time_end])?
    };
    let (hour, minute, second, millis) = time;
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    let year = match year {
        year @ 0..=49 => year + 2000,
        year @ 50..=99 => year + 1900,
        year => year,
    };
    Some(make_time_value(
        i64::from(year),
        month,
        day,
        time,
        f64::from(local_offset_ms),
    ))
}

#[cfg(feature = "local-date-parse")]
fn next_fast_token<'a>(input: &'a str, pos: &mut usize) -> Option<&'a str> {
    let bytes = input.as_bytes();
    while *pos < bytes.len() && (bytes[*pos].is_ascii_whitespace() || bytes[*pos] == b',') {
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return None;
    }
    let start = *pos;
    while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b',' {
        *pos += 1;
    }
    core::str::from_utf8(&bytes[start..*pos]).ok()
}

#[cfg(feature = "local-date-parse")]
type FastTime = ((u32, u32, u32, u32), Option<i32>);

#[cfg(feature = "local-date-parse")]
fn parse_fast_time_token(token: &str) -> Option<FastTime> {
    let bytes = token.as_bytes();
    let search_start = token.chars().next().map_or(0, char::len_utf8);
    let zone_index = bytes[search_start..]
        .iter()
        .position(|&byte| byte == b'+' || byte == b'-')
        .map_or(bytes.len(), |offset| search_start + offset);
    let mut time_part = &bytes[..zone_index];
    let zone_part = &token[zone_index..];
    let mut offset = None;
    if matches!(time_part.last(), Some(b'Z' | b'z')) {
        offset = Some(0);
        time_part = &time_part[..time_part.len() - 1];
    }
    let time = parse_time_bytes(time_part)?;
    if !zone_part.is_empty() {
        offset = Some(parse_offset_token(zone_part)?);
    }
    Some((time, offset))
}

/// Fast path for `<Month> <Day> <Year> [time] [zone]` ASCII dates; bails to legacy.
#[cfg(feature = "local-date-parse")]
fn parse_fast_month_name(input: &str, local_offset_ms: i32) -> Option<f64> {
    let mut pos = 0usize;
    let first = next_fast_token(input, &mut pos)?;
    let month = match month_index(first) {
        Some(month) => month,
        None if is_weekday_name(first) => month_index(next_fast_token(input, &mut pos)?)?,
        None => return None,
    };
    let day_token = next_fast_token(input, &mut pos)?;
    let (day, day_len) = classify_numeric_bytes(day_token.as_bytes())?;
    if day_len > 2 || day == 0 || day > 31 {
        return None;
    }
    let year = parse_u32_digits(next_fast_token(input, &mut pos)?.as_bytes())?;
    let mut time = (0u32, 0u32, 0u32, 0u32);
    let mut offset_min: Option<i32> = None;
    let mut next = next_fast_token(input, &mut pos);
    if let Some(token) = next
        && token.as_bytes().contains(&b':')
    {
        let (parsed, attached) = parse_fast_time_token(token)?;
        time = parsed;
        offset_min = attached;
        next = next_fast_token(input, &mut pos);
    }
    if let Some(token) = next {
        if token.as_bytes().contains(&b':') {
            return None;
        }
        offset_min = Some(parse_offset_token(token).or_else(|| zone_offset_minutes(token))?);
        next = next_fast_token(input, &mut pos);
    }
    if next.is_some() {
        return None;
    }
    let (hour, minute, second, millis) = time;
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    let year = match year {
        year @ 0..=49 => year + 2000,
        year @ 50..=99 => year + 1900,
        year => year,
    };
    let offset = match offset_min {
        Some(minutes) => f64::from(minutes) * MS_PER_MINUTE,
        None => f64::from(local_offset_ms),
    };
    Some(make_time_value(i64::from(year), month, day, time, offset))
}

#[cfg(feature = "local-date-parse")]
#[cold]
#[inline(never)]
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
pub fn parse_date(input: &str) -> f64 {
    parse_date_with_offset(input, 0)
}

/// Parses an ECMAScript date string, treating zone-less times as local time with `offset_ms`.
#[cfg(feature = "local-date-parse")]
pub fn parse_date_with_offset(input: &str, local_tz_offset_ms: i32) -> f64 {
    let trimmed = trim_ascii_whitespace(input);
    if trimmed.is_empty() {
        return f64::NAN;
    }
    if let Some(value) = parse_iso(trimmed, local_tz_offset_ms) {
        return value;
    }
    if let Some(value) = parse_fast_legacy(trimmed, local_tz_offset_ms) {
        return value;
    }
    if let Some(value) = parse_fast_month_name(trimmed, local_tz_offset_ms) {
        return value;
    }
    parse_legacy(trimmed, local_tz_offset_ms).unwrap_or(f64::NAN)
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
