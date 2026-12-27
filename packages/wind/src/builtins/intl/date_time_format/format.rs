// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Date and time part assembly and localized field values.

use std::borrow::Cow;

use super::temporal::convert_calendar_parts;
use super::{Config, DateParts};
use crate::builtins::date_math;
use crate::builtins::intl::parts::{Digits, Parts, digits_of};

#[optimize(size)]
pub(super) fn zone_offset_minutes(zone: &str) -> i64 {
    if zone.starts_with('+') || zone.starts_with('-') {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let parts: Vec<&str> = zone[1..].split(':').collect();
        let hours: i64 = parts[0].parse().unwrap_or(0);
        let minutes: i64 = parts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        return sign * (hours * 60 + minutes);
    }
    if let Some(rest) = zone.strip_prefix("Etc/GMT")
        && let Ok(hours) = rest.parse::<i64>()
    {
        return -hours * 60;
    }
    match zone {
        "America/Los_Angeles" => -480,
        "America/Vancouver" => -420,
        "America/Denver" => -420,
        "America/Chicago" => -360,
        "America/New_York" | "America/Toronto" => -300,
        "Europe/London" | "UTC" | "GMT" => 0,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Rome" | "Europe/Madrid" => 60,
        "Europe/Moscow" => 180,
        "Asia/Kolkata" | "Asia/Calcutta" => 330,
        "Asia/Shanghai" | "Asia/Singapore" | "Asia/Hong_Kong" | "Asia/Taipei" => 480,
        "Asia/Tokyo" | "Asia/Seoul" => 540,
        "Asia/Dubai" => 240,
        "Australia/Sydney" => 600,
        _ => 0,
    }
}
#[optimize(size)]
pub(super) fn local_components(config: &Config, time: f64) -> DateParts {
    let t = time + config.offset_minutes as f64 * 60_000.0;
    let year = date_math::year_from_time(t) as i64;
    let month = date_math::month_from_time(t) as usize;
    let day = date_math::date_from_time(t) as usize;
    let parts = DateParts {
        weekday: date_math::week_day(t) as usize,
        year,
        month,
        day,
        hour: date_math::hour_from_time(t) as usize,
        minute: date_math::min_from_time(t) as usize,
        second: date_math::sec_from_time(t) as usize,
        millis: date_math::ms_from_time(t) as usize,
        cal_year: year,
        cal_era_year: if year <= 0 { 1 - year } else { year },
        cal_month: month + 1,
        cal_day: day,
        cal_month_code: month + 1,
        cal_leap: false,
    };
    convert_calendar_parts(&config.calendar, parts)
}
pub(super) fn date_digits(system: &str) -> Digits {
    const DIGIT_MAP: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ taml=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩";
    digits_of(DIGIT_MAP, system)
}
const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ISLAMIC_MONTHS_SHORT: [&str; 12] = [
    "Muh.",
    "Saf.",
    "Rab. I",
    "Rab. II",
    "Jum. I",
    "Jum. II",
    "Raj.",
    "Sha.",
    "Ram.",
    "Shaw.",
    "Dhuʻl-Q.",
    "Dhuʻl-H.",
];
const ISLAMIC_MONTHS_LONG: [&str; 12] = [
    "Muharram",
    "Safar",
    "Rabiʻ I",
    "Rabiʻ II",
    "Jumada I",
    "Jumada II",
    "Rajab",
    "Shaʻban",
    "Ramadan",
    "Shawwal",
    "Dhuʻl-Qiʻdah",
    "Dhuʻl-Hijjah",
];
const WEEKDAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_LONG: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
#[optimize(size)]
fn month_name(calendar: &str, month: usize, style: &str) -> &'static str {
    let islamic = matches!(
        calendar,
        "islamic-civil" | "islamic-tbla" | "islamic-umalqura" | "islamic-rgsa"
    );
    let index = month.min(11);
    if islamic {
        return if style == "long" || style == "narrow" {
            ISLAMIC_MONTHS_LONG[index]
        } else {
            ISLAMIC_MONTHS_SHORT[index]
        };
    }
    if style == "long" {
        MONTHS_LONG[index]
    } else if style == "narrow" {
        &MONTHS_LONG[index][..1]
    } else {
        MONTHS_SHORT[index]
    }
}
#[optimize(size)]
fn day_period(hour: usize, style: &str) -> &'static str {
    let (period, narrow) = if hour < 5 {
        ("in the morning", "in the morning")
    } else if hour < 6 {
        ("noon", "n")
    } else if hour < 12 {
        ("in the afternoon", "in the afternoon")
    } else if hour < 18 {
        ("in the evening", "in the evening")
    } else {
        ("at night", "at night")
    };
    if style == "narrow" { narrow } else { period }
}
fn hour_cycle_of(config: &Config) -> &str {
    if !config.hour_cycle.is_empty() {
        config.hour_cycle.as_str()
    } else if config.hour12 {
        "h12"
    } else {
        "h23"
    }
}
#[optimize(size)]
fn hour_display(hour: usize, config: &Config) -> (usize, Option<&'static str>) {
    match hour_cycle_of(config) {
        "h11" => (hour % 12, Some(if hour < 12 { "AM" } else { "PM" })),
        "h12" => {
            let h = hour % 12;
            (
                if h == 0 { 12 } else { h },
                Some(if hour < 12 { "AM" } else { "PM" }),
            )
        }
        "h24" => (if hour == 0 { 24 } else { hour }, None),
        _ => (hour, None),
    }
}

fn chinese_year_name(year: i64) -> String {
    const STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
    const BRANCHES: [char; 12] = [
        '子', '丑', '寅', '卯', '辰', '巳', '午', '未', '申', '酉', '戌', '亥',
    ];
    let index = (year - 4).rem_euclid(60) as usize;
    format!("{}{}", STEMS[index % 10], BRANCHES[index % 12])
}
#[optimize(size)]
fn era_label(config: &Config, parts: DateParts) -> String {
    match config.calendar.as_str() {
        "chinese" | "dangi" => String::new(),
        "gregory" | "iso8601" => if parts.year <= 0 { "BC" } else { "AD" }.to_owned(),
        "ethiopic" => if parts.year <= 0 { "AA" } else { "AM" }.to_owned(),
        "buddhist" | "coptic" | "ethioaa" | "hebrew" | "indian" | "persian" => {
            format!("{} era", config.calendar)
        }
        _ => format!(
            "Era{}",
            if parts.year <= 0 {
                1 - parts.year
            } else {
                parts.year
            }
        ),
    }
}
#[optimize(size)]
fn push_era(out: &mut Parts, config: &Config, parts: DateParts) {
    if config.era.is_empty() {
        return;
    }
    let text = era_label(config, parts);
    if text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push("literal", " ");
    }
    out.push("era", &text);
}
#[optimize(size)]
fn hebrew_month_name(code: usize, leap: bool) -> &'static str {
    match (code, leap) {
        (1, _) => "Tishri",
        (2, _) => "Heshvan",
        (3, _) => "Kislev",
        (4, _) => "Tevet",
        (5, true) => "Adar I",
        (5, false) => "Shevat",
        (6, _) => "Adar",
        (7, _) => "Nisan",
        (8, _) => "Iyar",
        (9, _) => "Sivan",
        (10, _) => "Tamuz",
        (11, _) => "Av",
        (12, _) => "Elul",
        _ => "",
    }
}
fn lunisolar_month_text(parts: &DateParts) -> String {
    if parts.cal_leap {
        format!("{}bis", parts.cal_month_code)
    } else {
        parts.cal_month_code.to_string()
    }
}
#[optimize(size)]
pub(super) fn calendar_month_name(
    config: &Config,
    parts: &DateParts,
    style: &str,
) -> Cow<'static, str> {
    match config.calendar.as_str() {
        "hebrew" => hebrew_month_name(parts.cal_month_code, parts.cal_leap).into(),
        "chinese" | "dangi" => {
            if style == "numeric" || style == "2-digit" {
                lunisolar_month_text(parts).into()
            } else {
                format!("Month {}", lunisolar_month_text(parts)).into()
            }
        }
        calendar => month_name(calendar, parts.cal_month.saturating_sub(1).min(11), style).into(),
    }
}
fn push_number(out: &mut Parts, config: &Config, kind: &'static str, value: usize, width: usize) {
    out.push_number(kind, value as i64, width, &config.digits);
}
pub(super) fn push_day(out: &mut Parts, config: &Config, parts: &DateParts) {
    push_number(out, config, "day", parts.cal_day, 1);
}
#[optimize(size)]
pub(super) fn push_month_number(out: &mut Parts, config: &Config, parts: &DateParts) {
    match config.calendar.as_str() {
        "chinese" | "dangi" => {
            out.push_localized("month", &lunisolar_month_text(parts), &config.digits);
        }
        "hebrew" => {
            let name = hebrew_month_name(parts.cal_month_code, parts.cal_leap);
            out.push("month", name);
        }
        _ => push_number(out, config, "month", parts.cal_month, 1),
    }
}
pub(super) fn push_full_year(out: &mut Parts, config: &Config, parts: &DateParts) {
    out.push_number("year", parts.cal_era_year, 1, &config.digits);
}
pub(super) fn push_short_year(out: &mut Parts, config: &Config, parts: &DateParts) {
    out.push_number(
        "year",
        parts.cal_era_year.rem_euclid(100),
        2,
        &config.digits,
    );
}
fn push_year(out: &mut Parts, config: &Config, parts: &DateParts) {
    if config.year == "2-digit" {
        push_short_year(out, config, parts);
    } else {
        push_full_year(out, config, parts);
    }
}
#[optimize(size)]
fn format_date_parts(config: &Config, parts: DateParts) -> Parts {
    let mut out = Parts::roomy();
    let chinese = matches!(config.calendar.as_str(), "chinese" | "dangi");
    if chinese && config.date_style.is_empty() && !config.year.is_empty() {
        let language = config.locale.split('-').next().unwrap_or("en");
        out.push_number("relatedYear", parts.cal_year, 1, &config.digits);
        if language == "zh" {
            out.push("yearName", &chinese_year_name(parts.cal_year));
            out.push("literal", "年");
        } else {
            out.push("literal", " ");
            out.push("yearName", &chinese_year_name(parts.cal_year));
        }
        let has_month = !config.month.is_empty();
        let has_day = !config.day.is_empty();
        if has_month || has_day {
            out.push("literal", " ");
            if has_month {
                let value = calendar_month_name(config, &parts, &config.month);
                out.push_localized("month", &value, &config.digits);
            }
            if has_day {
                if has_month {
                    out.push("literal", "/");
                }
                push_day(&mut out, config, &parts);
            }
        }
        push_era(&mut out, config, parts);
        return out;
    }
    if !config.date_style.is_empty() {
        match config.date_style.as_str() {
            "full" => {
                out.push("weekday", WEEKDAYS_LONG[parts.weekday]);
                out.push("literal", ", ");
                out.push("month", &calendar_month_name(config, &parts, "long"));
                out.push("literal", " ");
                push_day(&mut out, config, &parts);
                out.push("literal", ", ");
                push_year(&mut out, config, &parts);
            }
            "long" | "medium" => {
                let style = match config.date_style.as_str() {
                    "long" => "long",
                    _ => "short",
                };
                out.push("month", &calendar_month_name(config, &parts, style));
                out.push("literal", " ");
                push_day(&mut out, config, &parts);
                out.push("literal", ", ");
                push_year(&mut out, config, &parts);
            }
            _ => {
                push_month_number(&mut out, config, &parts);
                out.push("literal", "/");
                push_day(&mut out, config, &parts);
                out.push("literal", "/");
                push_short_year(&mut out, config, &parts);
            }
        }
        return out;
    }
    let mut date_written = false;
    if !config.weekday.is_empty() {
        let name = match config.weekday.as_str() {
            "long" => WEEKDAYS_LONG[parts.weekday],
            "narrow" => &WEEKDAYS_LONG[parts.weekday][..1],
            _ => WEEKDAYS_SHORT[parts.weekday],
        };
        out.push("weekday", name);
        date_written = true;
    }
    let has_year = !config.year.is_empty();
    let has_month = !config.month.is_empty();
    let has_day = !config.day.is_empty();
    let month_is_name = has_month
        && (config.calendar == "hebrew" || !matches!(config.month.as_str(), "numeric" | "2-digit"));
    let numeric_month = !month_is_name;
    if has_month && has_day && !has_year && config.day != "2-digit" && config.calendar != "hebrew" {
        push_month_number(&mut out, config, &parts);
        out.push("literal", "/");
        push_day(&mut out, config, &parts);
        push_era(&mut out, config, parts);
        return out;
    }
    if has_year && has_month && has_day && numeric_month {
        let language = config.locale.split('-').next().unwrap_or("en");
        if language == "de" {
            push_day(&mut out, config, &parts);
            out.push("literal", ".");
            push_month_number(&mut out, config, &parts);
            out.push("literal", ".");
            push_year(&mut out, config, &parts);
        } else {
            push_month_number(&mut out, config, &parts);
            out.push("literal", "/");
            push_day(&mut out, config, &parts);
            out.push("literal", "/");
            push_year(&mut out, config, &parts);
        }
        push_era(&mut out, config, parts);
        return out;
    }
    if has_year && has_month && !has_day && numeric_month {
        push_month_number(&mut out, config, &parts);
        out.push("literal", "/");
        push_year(&mut out, config, &parts);
        push_era(&mut out, config, parts);
        return out;
    }
    if month_is_name {
        let name = calendar_month_name(config, &parts, &config.month);
        if date_written {
            out.push("literal", " ");
        }
        out.push("month", &name);
        if has_day {
            out.push("literal", " ");
            push_day(&mut out, config, &parts);
        }
        if has_year {
            out.push("literal", ", ");
            push_year(&mut out, config, &parts);
        }
    } else {
        if has_month {
            if date_written {
                out.push("literal", " ");
            }
            push_month_number(&mut out, config, &parts);
            date_written = true;
        }
        if has_day {
            if date_written {
                out.push("literal", " ");
            }
            push_day(&mut out, config, &parts);
            date_written = true;
        }
        if has_year {
            if date_written {
                out.push("literal", " ");
            }
            push_year(&mut out, config, &parts);
        }
    }
    push_era(&mut out, config, parts);
    out
}

/// Writes the first digits of the milliseconds.
/// The rest is cut off, as the time has not come to the next digit yet.
fn push_fraction(out: &mut Parts, config: &Config, millis: usize) {
    let width = config.fractional as usize;
    let value = millis / 10usize.pow(3u32.saturating_sub(config.fractional));
    push_number(out, config, "fractionalSecond", value, width);
}

#[optimize(size)]
fn format_time_parts(config: &Config, parts: DateParts, include_zone: bool) -> Parts {
    let mut out = Parts::default();
    let decimal_sep = if matches!(config.numbering_system.as_str(), "arab" | "arabext") {
        "\u{66b}"
    } else {
        "."
    };
    let mut wrote = false;
    let time_style = config.time_style.as_str();
    let need_hour = !time_style.is_empty() || !config.hour.is_empty();
    let need_minute = !time_style.is_empty() || !config.minute.is_empty();
    let need_second = matches!(time_style, "medium" | "long" | "full")
        || !config.second.is_empty()
        || config.fractional > 0;
    if need_hour {
        let (h, marker) = hour_display(parts.hour, config);
        let two_digit = config.hour == "2-digit" || matches!(hour_cycle_of(config), "h23" | "h24");
        push_number(&mut out, config, "hour", h, if two_digit { 2 } else { 1 });
        wrote = true;
        if need_minute {
            out.push("literal", ":");
            push_number(&mut out, config, "minute", parts.minute, 2);
        }
        if need_second {
            out.push("literal", ":");
            push_number(&mut out, config, "second", parts.second, 2);
        }
        if config.fractional > 0 {
            out.push("literal", decimal_sep);
            push_fraction(&mut out, config, parts.millis);
        }
        if let Some(marker) = marker {
            out.push("literal", " ");
            let value = if !config.day_period.is_empty() {
                day_period(parts.hour, &config.day_period)
            } else {
                marker
            };
            out.push("dayPeriod", value);
        } else if !config.day_period.is_empty() && time_style.is_empty() {
            out.push("literal", " ");
            out.push("dayPeriod", day_period(parts.hour, &config.day_period));
        }
    } else if !config.day_period.is_empty() && time_style.is_empty() {
        out.push("dayPeriod", day_period(parts.hour, &config.day_period));
        wrote = true;
    } else if !config.minute.is_empty() {
        if need_second {
            push_number(&mut out, config, "minute", parts.minute, 2);
            out.push("literal", ":");
            push_number(&mut out, config, "second", parts.second, 2);
            if config.fractional > 0 {
                out.push("literal", decimal_sep);
                push_fraction(&mut out, config, parts.millis);
            }
        } else {
            push_number(&mut out, config, "minute", parts.minute, 1);
        }
        wrote = true;
    } else if !config.second.is_empty() {
        push_number(&mut out, config, "second", parts.second, 1);
        wrote = true;
    } else if config.fractional > 0 {
        push_fraction(&mut out, config, parts.millis);
        wrote = true;
    }
    if include_zone
        && (time_style == "full" || time_style == "long" || !config.time_zone_name.is_empty())
    {
        let name = if config.time_zone_name == "longOffset"
            || time_style == "full"
            || (time_style.is_empty() && config.time_zone_name == "long")
        {
            time_zone_long(&config.time_zone)
        } else {
            time_zone_short(&config.time_zone)
        };
        if wrote {
            out.push("literal", " ");
        }
        out.push("timeZoneName", &name);
    }
    out
}
#[optimize(size)]
fn offset_zone_name(zone: &str) -> Option<String> {
    let sign_char = zone.chars().next()?;
    if sign_char != '+' && sign_char != '-' {
        return None;
    }
    let parts: Vec<&str> = zone[1..].split(':').collect();
    let hours: i64 = parts.first().and_then(|value| value.parse().ok())?;
    let minutes: i64 = parts
        .get(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    if hours == 0 && minutes == 0 {
        return Some("GMT".to_owned());
    }
    if minutes == 0 {
        return Some(format!("GMT{sign_char}{hours}"));
    }
    Some(format!("GMT{sign_char}{hours}:{minutes:02}"))
}
#[optimize(size)]
fn time_zone_short(zone: &str) -> String {
    if let Some(name) = offset_zone_name(zone) {
        return name;
    }
    if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" {
        "UTC".to_owned()
    } else if zone == "Asia/Calcutta" || zone == "Asia/Kolkata" {
        "Kolkata".to_owned()
    } else {
        match zone {
            "Europe/Vienna" | "Europe/Berlin" | "Europe/Paris" | "Europe/Rome"
            | "Europe/Madrid" => "CET".to_owned(),
            "America/New_York" | "America/Toronto" => "EST".to_owned(),
            "America/Los_Angeles" | "America/Vancouver" => "PST".to_owned(),
            _ => zone.rsplit('/').next().unwrap_or(zone).to_owned(),
        }
    }
}
#[optimize(size)]
fn time_zone_long(zone: &str) -> String {
    if let Some(name) = offset_zone_name(zone) {
        return if name == "GMT" {
            "Coordinated Universal Time".to_owned()
        } else {
            name
        };
    }
    if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" {
        return "Coordinated Universal Time".to_owned();
    }
    match zone {
        "Europe/Vienna" | "Europe/Berlin" | "Europe/Paris" | "Europe/Rome" | "Europe/Madrid" => {
            "Central European Standard Time".to_owned()
        }
        "America/New_York" | "America/Toronto" => "Eastern Standard Time".to_owned(),
        "America/Los_Angeles" | "America/Vancouver" => "Pacific Standard Time".to_owned(),
        _ => time_zone_short(zone),
    }
}

#[optimize(size)]
pub(super) fn assemble_parts(config: &Config, parts: DateParts, include_zone: bool) -> Parts {
    let styled = !config.date_style.is_empty() || !config.time_style.is_empty();
    let has_date = if styled {
        !config.date_style.is_empty()
    } else {
        !config.weekday.is_empty()
            || !config.era.is_empty()
            || !config.year.is_empty()
            || !config.month.is_empty()
            || !config.day.is_empty()
    };
    let has_time = !styled || !config.time_style.is_empty();
    let mut out = if has_date {
        format_date_parts(config, parts)
    } else {
        Parts::default()
    };
    if has_time {
        let time = format_time_parts(config, parts, include_zone);
        if has_date && !time.is_empty() {
            out.push("literal", ", ");
        }
        out.append(&time);
    }
    out
}
