// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 ISO-8601 and RFC-2822 date string parsing.

use super::super::date_math::{MS_PER_MINUTE, make_date, make_day, make_time, time_clip};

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
fn build_iso_time(
    year: i64,
    month: u32,
    day: u32,
    time: (u32, u32, u32, u32),
    offset_ms: f64,
) -> Option<f64> {
    let day_number = make_day(year as f64, f64::from(month - 1), f64::from(day));
    let time_ms = make_time(
        f64::from(time.0),
        f64::from(time.1),
        f64::from(time.2),
        f64::from(time.3),
    );
    Some(time_clip(make_date(day_number, time_ms) - offset_ms))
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
fn parse_iso(input: &str, local_offset_ms: i32) -> Option<f64> {
    let bytes = input.as_bytes();
    let (year, mut pos) = parse_iso_year(bytes)?;
    if pos == bytes.len() {
        return build_iso_time(year, 1, 1, (0, 0, 0, 0), 0.0);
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
        return build_iso_time(year, month, 1, (0, 0, 0, 0), 0.0);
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
        return build_iso_time(year, month, day, (0, 0, 0, 0), 0.0);
    }
    if !matches!(bytes[pos], b'T' | b't' | b' ') {
        return None;
    }
    let (time, next) = parse_iso_time_fields(bytes, pos + 1)?;
    pos = next;
    if time.0 == 24 && (time.1 != 0 || time.2 != 0 || time.3 != 0) {
        return None;
    }
    let offset = match bytes.get(pos) {
        None => f64::from(local_offset_ms),
        Some(b'Z' | b'z') => {
            pos += 1;
            if pos != bytes.len() {
                return None;
            }
            0.0
        }
        Some(b'+' | b'-') => {
            let (offset, next) = parse_iso_offset(bytes, pos)?;
            if next != bytes.len() {
                return None;
            }
            offset
        }
        Some(_) => return None,
    };
    build_iso_time(year, month, day, time, offset)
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
fn legacy_result(fields: LegacyFields, local_offset_ms: i32) -> Option<f64> {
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
    let offset = fields
        .offset_min
        .map(|minutes| f64::from(minutes) * MS_PER_MINUTE)
        .unwrap_or_else(|| f64::from(local_offset_ms));
    Some(time_clip(local - offset))
}
fn parse_legacy(input: &str, local_offset_ms: i32) -> Option<f64> {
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
    legacy_result(fields, local_offset_ms)
}
/// Parses an ECMAScript date string, treating zone-less times as UTC.
pub fn parse_date(input: &str) -> f64 {
    parse_date_with_offset(input, 0)
}
/// Parses an ECMAScript date string, treating zone-less times as local time with `offset_ms`.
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
