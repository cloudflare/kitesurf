// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Date and time part assembly and localized field values.

use super::temporal::convert_calendar_parts;
use super::{Config, DateParts};
use crate::builtins::date_math;

fn zone_offset_minutes(zone: &str) -> i64 {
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
pub(super) fn local_components(config: &Config, time: f64) -> DateParts {
    let t = time + zone_offset_minutes(&config.time_zone) as f64 * 60_000.0;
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
pub(super) fn localize(text: &str, system: &str) -> String {
    const DIGIT_MAP: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ taml=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩";
    if system == "latn" || !text.bytes().any(|byte| byte.is_ascii_digit()) {
        return text.to_owned();
    }
    let mut map: Vec<char> = "0123456789".chars().collect();
    let prefix = format!("{system}=");
    for entry in DIGIT_MAP.split_ascii_whitespace() {
        if let Some(rest) = entry.strip_prefix(&prefix)
            && rest.chars().count() == 10
        {
            map = rest.chars().collect();
            break;
        }
    }
    text.chars()
        .map(|ch| {
            if ch.is_ascii_digit() {
                map[(ch as u8 - b'0') as usize]
            } else {
                ch
            }
        })
        .collect()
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
fn pad2(value: usize) -> String {
    format!("{value:02}")
}

fn chinese_year_name(year: i64) -> String {
    const STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
    const BRANCHES: [char; 12] = [
        '子', '丑', '寅', '卯', '辰', '巳', '午', '未', '申', '酉', '戌', '亥',
    ];
    let index = (year - 4).rem_euclid(60) as usize;
    format!("{}{}", STEMS[index % 10], BRANCHES[index % 12])
}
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
fn push_era(out: &mut Vec<(String, String)>, config: &Config, era_text: &str) {
    if config.era.is_empty() || era_text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(("literal".to_owned(), " ".to_owned()));
    }
    out.push(("era".to_owned(), era_text.to_owned()));
}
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
pub(super) fn calendar_month_name(config: &Config, parts: &DateParts, style: &str) -> String {
    match config.calendar.as_str() {
        "hebrew" => hebrew_month_name(parts.cal_month_code, parts.cal_leap).to_owned(),
        "chinese" | "dangi" => {
            if style == "numeric" || style == "2-digit" {
                lunisolar_month_text(parts)
            } else {
                format!("Month {}", lunisolar_month_text(parts))
            }
        }
        calendar => {
            month_name(calendar, parts.cal_month.saturating_sub(1).min(11), style).to_owned()
        }
    }
}
pub(super) fn month_number_text(config: &Config, parts: &DateParts) -> String {
    match config.calendar.as_str() {
        "chinese" | "dangi" => lunisolar_month_text(parts),
        "hebrew" => hebrew_month_name(parts.cal_month_code, parts.cal_leap).to_owned(),
        _ => parts.cal_month.to_string(),
    }
}
fn year_text(config: &Config, parts: &DateParts) -> String {
    let display = parts.cal_era_year;
    if config.year == "2-digit" {
        format!("{:02}", display.rem_euclid(100))
    } else {
        display.to_string()
    }
}
fn format_date_parts(config: &Config, parts: DateParts) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| {
        out.push((kind.to_owned(), text));
    };
    let era_text = era_label(config, parts);
    let era_text = era_text.as_str();
    let chinese = matches!(config.calendar.as_str(), "chinese" | "dangi");
    if chinese && config.date_style.is_empty() && !config.year.is_empty() {
        let language = config.locale.split('-').next().unwrap_or("en");
        push(
            &mut out,
            "relatedYear",
            localize_text(&parts.cal_year.to_string()),
        );
        if language == "zh" {
            push(&mut out, "yearName", chinese_year_name(parts.cal_year));
            push(&mut out, "literal", "年".to_owned());
        } else {
            push(&mut out, "literal", " ".to_owned());
            push(&mut out, "yearName", chinese_year_name(parts.cal_year));
        }
        let has_month = !config.month.is_empty();
        let has_day = !config.day.is_empty();
        if has_month || has_day {
            push(&mut out, "literal", " ".to_owned());
            if has_month {
                let value = if config.month == "numeric" || config.month == "2-digit" {
                    lunisolar_month_text(&parts)
                } else {
                    calendar_month_name(config, &parts, &config.month)
                };
                push(&mut out, "month", localize_text(&value));
            }
            if has_day {
                if has_month {
                    push(&mut out, "literal", "/".to_owned());
                }
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            }
        }
        push_era(&mut out, config, era_text);
        return out;
    }
    if !config.date_style.is_empty() {
        match config.date_style.as_str() {
            "full" => {
                push(&mut out, "weekday", WEEKDAYS_LONG[parts.weekday].to_owned());
                push(&mut out, "literal", ", ".to_owned());
                push(
                    &mut out,
                    "month",
                    calendar_month_name(config, &parts, "long"),
                );
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
                push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&year_text(config, &parts)));
            }
            "long" | "medium" => {
                push(
                    &mut out,
                    "month",
                    calendar_month_name(
                        config,
                        &parts,
                        if config.date_style == "long" {
                            "long"
                        } else {
                            "short"
                        },
                    ),
                );
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
                push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&year_text(config, &parts)));
            }
            _ => {
                push(
                    &mut out,
                    "month",
                    localize_text(&month_number_text(config, &parts)),
                );
                push(&mut out, "literal", "/".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
                push(&mut out, "literal", "/".to_owned());
                let two = format!("{:02}", parts.cal_era_year.rem_euclid(100));
                push(&mut out, "year", localize_text(&two));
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
        push(&mut out, "weekday", name.to_owned());
        date_written = true;
    }
    let has_year = !config.year.is_empty();
    let has_month = !config.month.is_empty();
    let has_day = !config.day.is_empty();
    let month_is_name = has_month
        && (config.calendar == "hebrew" || !matches!(config.month.as_str(), "numeric" | "2-digit"));
    let numeric_month = !month_is_name;
    if has_month && has_day && !has_year && config.day != "2-digit" && config.calendar != "hebrew" {
        push(
            &mut out,
            "month",
            localize_text(&month_number_text(config, &parts)),
        );
        push(&mut out, "literal", "/".to_owned());
        push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
        push_era(&mut out, config, era_text);
        return out;
    }
    if has_year && has_month && has_day && numeric_month {
        let language = config.locale.split('-').next().unwrap_or("en");
        if language == "de" {
            push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            push(&mut out, "literal", ".".to_owned());
            push(
                &mut out,
                "month",
                localize_text(&month_number_text(config, &parts)),
            );
            push(&mut out, "literal", ".".to_owned());
            push(&mut out, "year", localize_text(&year_text(config, &parts)));
        } else {
            push(
                &mut out,
                "month",
                localize_text(&month_number_text(config, &parts)),
            );
            push(&mut out, "literal", "/".to_owned());
            push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            push(&mut out, "literal", "/".to_owned());
            push(&mut out, "year", localize_text(&year_text(config, &parts)));
        }
        push_era(&mut out, config, era_text);
        return out;
    }
    if has_year && has_month && !has_day && numeric_month {
        push(
            &mut out,
            "month",
            localize_text(&month_number_text(config, &parts)),
        );
        push(&mut out, "literal", "/".to_owned());
        push(&mut out, "year", localize_text(&year_text(config, &parts)));
        push_era(&mut out, config, era_text);
        return out;
    }
    if month_is_name {
        let name = calendar_month_name(config, &parts, &config.month);
        if date_written {
            push(&mut out, "literal", " ".to_owned());
        }
        push(&mut out, "month", name);
        if has_day {
            push(&mut out, "literal", " ".to_owned());
            push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
        }
        if has_year {
            push(&mut out, "literal", ", ".to_owned());
            push(&mut out, "year", localize_text(&year_text(config, &parts)));
        }
    } else {
        if has_month {
            if date_written {
                push(&mut out, "literal", " ".to_owned());
            }
            push(
                &mut out,
                "month",
                localize_text(&month_number_text(config, &parts)),
            );
            date_written = true;
        }
        if has_day {
            if date_written {
                push(&mut out, "literal", " ".to_owned());
            }
            push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            date_written = true;
        }
        if has_year {
            if date_written {
                push(&mut out, "literal", " ".to_owned());
            }
            push(&mut out, "year", localize_text(&year_text(config, &parts)));
        }
    }
    push_era(&mut out, config, era_text);
    out
}

fn format_time_parts(
    config: &Config,
    parts: DateParts,
    include_zone: bool,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let decimal_sep = if matches!(config.numbering_system.as_str(), "arab" | "arabext") {
        "\u{66b}"
    } else {
        "."
    };
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| {
        out.push((kind.to_owned(), text));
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
        let hour_text = if two_digit { pad2(h) } else { h.to_string() };
        push(&mut out, "hour", localize_text(&hour_text));
        wrote = true;
        if need_minute {
            push(&mut out, "literal", ":".to_owned());
            push(&mut out, "minute", localize_text(&pad2(parts.minute)));
        }
        if need_second {
            push(&mut out, "literal", ":".to_owned());
            push(&mut out, "second", localize_text(&pad2(parts.second)));
        }
        if config.fractional > 0 {
            push(&mut out, "literal", decimal_sep.to_owned());
            let digits = format!("{:03}", parts.millis);
            push(
                &mut out,
                "fractionalSecond",
                localize_text(&digits[..config.fractional as usize]),
            );
        }
        if let Some(marker) = marker {
            push(&mut out, "literal", " ".to_owned());
            let value = if !config.day_period.is_empty() {
                day_period(parts.hour, &config.day_period)
            } else {
                marker
            };
            push(&mut out, "dayPeriod", value.to_owned());
        } else if !config.day_period.is_empty() && time_style.is_empty() {
            push(&mut out, "literal", " ".to_owned());
            push(
                &mut out,
                "dayPeriod",
                day_period(parts.hour, &config.day_period).to_owned(),
            );
        }
    } else if !config.day_period.is_empty() && time_style.is_empty() {
        push(
            &mut out,
            "dayPeriod",
            day_period(parts.hour, &config.day_period).to_owned(),
        );
        wrote = true;
    } else if !config.minute.is_empty() {
        if need_second {
            push(&mut out, "minute", localize_text(&pad2(parts.minute)));
            push(&mut out, "literal", ":".to_owned());
            push(&mut out, "second", localize_text(&pad2(parts.second)));
            if config.fractional > 0 {
                push(&mut out, "literal", decimal_sep.to_owned());
                let digits = format!("{:03}", parts.millis);
                push(
                    &mut out,
                    "fractionalSecond",
                    localize_text(&digits[..config.fractional as usize]),
                );
            }
        } else {
            push(&mut out, "minute", localize_text(&parts.minute.to_string()));
        }
        wrote = true;
    } else if !config.second.is_empty() {
        push(&mut out, "second", localize_text(&parts.second.to_string()));
        wrote = true;
    } else if config.fractional > 0 {
        let digits = format!("{:03}", parts.millis);
        push(
            &mut out,
            "fractionalSecond",
            localize_text(&digits[..config.fractional as usize]),
        );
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
            push(&mut out, "literal", " ".to_owned());
        }
        push(&mut out, "timeZoneName", name);
    }
    out
}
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

pub(super) fn assemble_parts(
    config: &Config,
    parts: DateParts,
    include_zone: bool,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if !config.date_style.is_empty() || !config.time_style.is_empty() {
        if !config.date_style.is_empty() {
            out.extend(format_date_parts(config, parts));
        }
        if !config.time_style.is_empty() {
            if !out.is_empty() {
                out.push(("literal".to_owned(), ", ".to_owned()));
            }
            out.extend(format_time_parts(config, parts, include_zone));
        }
        return out;
    }
    let date_parts = format_date_parts(config, parts);
    let time_parts = format_time_parts(config, parts, include_zone);
    let has_date = !config.weekday.is_empty()
        || !config.era.is_empty()
        || !config.year.is_empty()
        || !config.month.is_empty()
        || !config.day.is_empty();
    if has_date && !time_parts.is_empty() {
        out.extend(date_parts);
        out.push(("literal".to_owned(), ", ".to_owned()));
        out.extend(time_parts);
    } else if has_date {
        out.extend(date_parts);
    } else {
        out.extend(time_parts);
    }
    out
}
