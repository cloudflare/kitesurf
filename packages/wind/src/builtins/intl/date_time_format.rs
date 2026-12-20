// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DateTimeFormat`, formatting, parts, and resolved options.

use super::{BRAND_DATE_TIME_FORMAT, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, alloc_intl_instance, brand_state, canonicalize_locale_list, canonicalize_tag, canonicalize_uvalue, get_option_bool, get_option_enum, get_option_number, get_option_string, install_constructor, join_fields, make_array_owned, make_bound_function, new_object, object_proto, options_object, proto_for_call, sorted_list, split_fields, CALENDARS, NUMBERING_SYSTEMS};
use crate::builtins::date_math;
use crate::builtins::{R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::value::Value;
use crate::vm::Vm;

#[derive(Clone, Debug)]
struct Config { locale: String, calendar: String, numbering_system: String, time_zone: String, hour_cycle: String, hour12: bool, has_hour: bool, weekday: String, era: String, year: String, month: String, day: String, day_period: String, hour: String, minute: String, second: String, fractional: u32, time_zone_name: String, date_style: String, time_style: String }

impl Config {
    fn encode(&self) -> String {
        join_fields(&[self.locale.clone(), self.calendar.clone(), self.numbering_system.clone(), self.time_zone.clone(), self.hour_cycle.clone(), self.hour12.to_string(), self.has_hour.to_string(), self.weekday.clone(), self.era.clone(), self.year.clone(), self.month.clone(), self.day.clone(), self.day_period.clone(), self.hour.clone(), self.minute.clone(), self.second.clone(), self.fractional.to_string(), self.time_zone_name.clone(), self.date_style.clone(), self.time_style.clone()])
    }
    fn decode(text: &str) -> Self {
        let fields = split_fields(text); let get = |index: usize| fields.get(index).cloned().unwrap_or_default();
        Config { locale: get(0), calendar: get(1), numbering_system: get(2), time_zone: get(3), hour_cycle: get(4), hour12: get(5) == "true", has_hour: get(6) == "true", weekday: get(7), era: get(8), year: get(9), month: get(10), day: get(11), day_period: get(12), hour: get(13), minute: get(14), second: get(15), fractional: get(16).parse().unwrap_or(0), time_zone_name: get(17), date_style: get(18), time_style: get(19) }
    }
}

fn valid_type_value(value: &str) -> bool { !value.is_empty() && value.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())) }

fn canonical_time_zone(input: &str) -> Option<String> {
    if input.is_empty() || !input.is_ascii() { return None }
    let bytes = input.as_bytes();
    if bytes[0] == b'+' || bytes[0] == b'-' {
        let digits = &input[1..];
        let (hours, minutes) = match digits.len() { 2 => (&digits[..2], "00"), 4 => (&digits[..2], &digits[2..]), 5 if digits.as_bytes()[2] == b':' => (&digits[..2], &digits[3..]), _ => return None };
        if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) { return None }
        let hour: u32 = hours.parse().ok()?; let minute: u32 = minutes.parse().ok()?;
        if hour > 23 || minute > 59 { return None }
        return Some(format!("{}{hour:02}:{minute:02}", bytes[0] as char));
    }
    let lower = input.to_ascii_lowercase();
    let special = match lower.as_str() {
        "utc" => Some("UTC"), "gmt" => Some("GMT"), "etc/utc" => Some("Etc/UTC"), "etc/gmt" => Some("Etc/GMT"),
        "etc/gmt0" => Some("Etc/GMT0"), "etc/uct" => Some("Etc/UCT"), "universal" => Some("Universal"),
        "zulu" => Some("Zulu"), "w-su" => Some("W-SU"), "uct" => Some("UCT"), "nz" => Some("NZ"), "gb" => Some("GB"),
        "eire" => Some("Eire"), "cuba" => Some("Cuba"), "egypt" => Some("Egypt"), "hongkong" => Some("Hongkong"),
        "iceland" => Some("Iceland"), "iran" => Some("Iran"), "israel" => Some("Israel"), "jamaica" => Some("Jamaica"),
        "japan" => Some("Japan"), "libya" => Some("Libya"), "poland" => Some("Poland"), "portugal" => Some("Portugal"),
        "singapore" => Some("Singapore"), "turkey" => Some("Turkey"), "cst6cdt" => Some("CST6CDT"),
        "est5edt" => Some("EST5EDT"), "mst7mdt" => Some("MST7MDT"), "pst8pdt" => Some("PST8PDT"), _ => None,
    };
    if let Some(mapped) = special { return Some(mapped.to_owned()) }
    if let Some(rest) = lower.strip_prefix("etc/gmt") && !rest.is_empty()
        && (rest.bytes().next() == Some(b'+') || rest.bytes().next() == Some(b'-'))
        && rest.len() <= 3 && rest[1..].bytes().all(|b| b.is_ascii_digit()) { return Some(format!("Etc/GMT{rest}")) }
    if !input.contains('/') { return None }
    for part in input.split('/') {
        if part.is_empty() || part.len() > 14 || part.starts_with('.') || !part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) { return None }
    }
    let mixed = input.bytes().any(|b| b.is_ascii_lowercase()) && input.bytes().any(|b| b.is_ascii_uppercase());
    if mixed { return Some(input.to_owned()) }
    let mut out = String::new();
    for (part_index, part) in input.split('/').enumerate() {
        if part_index > 0 { out.push('/'); }
        let mut start = true;
        for ch in part.chars() {
            if start { out.push(ch.to_ascii_uppercase()); start = false; }
            else if matches!(ch, '_' | '-') { out.push(ch); start = true; }
            else { out.push(ch.to_ascii_lowercase()); }
        }
    }
    Some(out)
}

fn calendar_name(locale_ca: Option<String>, option: Option<String>) -> (String, bool) {
    let raw = option.or(locale_ca);
    let Some(raw) = raw else { return ("gregory".to_owned(), false) };
    let canonical = canonicalize_uvalue("ca", &raw);
    let resolved = match canonical.as_str() {
        "islamic" | "islamic-rgsa" => "islamic-civil",
        other if sorted_list(CALENDARS).contains(&other) => other, _ => "gregory",
    };
    (resolved.to_owned(), raw == resolved)
}
fn numbering_system_name(locale_nu: Option<String>, option: Option<String>) -> (String, bool) {
    let raw = option.or(locale_nu);
    let Some(raw) = raw else { return ("latn".to_owned(), false) };
    if sorted_list(NUMBERING_SYSTEMS).contains(&raw.as_str()) { (raw.clone(), true) } else { ("latn".to_owned(), false) }
}

fn date_time_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let calendar_option = match get_option_string(vm, host, options, "calendar")? {
        Some(value) => { let lower = value.to_ascii_lowercase(); if !valid_type_value(&lower) { return Err(err(ErrorKind::RangeError, "invalid calendar")) } Some(lower) }
        None => None,
    };
    let numbering_option = match get_option_string(vm, host, options, "numberingSystem")? {
        Some(value) => { let lower = value.to_ascii_lowercase(); if !valid_type_value(&lower) { return Err(err(ErrorKind::RangeError, "invalid numberingSystem")) } Some(lower) }
        None => None,
    };
    let hour12_option = get_option_bool(vm, host, options, "hour12")?;
    let hour_cycle_option = get_option_enum(vm, host, options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    let time_zone_option = get_option_string(vm, host, options, "timeZone")?;
    let time_zone = match time_zone_option {
        Some(value) => canonical_time_zone(&value).ok_or_else(|| err(ErrorKind::RangeError, "invalid time zone"))?,
        None => "UTC".to_owned(),
    };
    let weekday = get_option_enum(vm, host, options, "weekday", &["narrow", "short", "long"])?;
    let era = get_option_enum(vm, host, options, "era", &["narrow", "short", "long"])?;
    let year = get_option_enum(vm, host, options, "year", &["2-digit", "numeric"])?;
    let month = get_option_enum(vm, host, options, "month", &["2-digit", "numeric", "narrow", "short", "long"])?;
    let day = get_option_enum(vm, host, options, "day", &["2-digit", "numeric"])?;
    let day_period = get_option_enum(vm, host, options, "dayPeriod", &["narrow", "short", "long"])?;
    let hour = get_option_enum(vm, host, options, "hour", &["2-digit", "numeric"])?;
    let minute = get_option_enum(vm, host, options, "minute", &["2-digit", "numeric"])?;
    let second = get_option_enum(vm, host, options, "second", &["2-digit", "numeric"])?;
    let fractional = get_option_number(vm, host, options, "fractionalSecondDigits", 1.0, 3.0)?.map_or(0, |value| value as u32);
    let time_zone_name = get_option_enum(vm, host, options, "timeZoneName", &["short", "long", "shortOffset", "longOffset", "shortGeneric", "longGeneric"])?;
    let _format_matcher = get_option_enum(vm, host, options, "formatMatcher", &["basic", "best fit"])?;
    let date_style = get_option_enum(vm, host, options, "dateStyle", &["full", "long", "medium", "short"])?;
    let time_style = get_option_enum(vm, host, options, "timeStyle", &["full", "long", "medium", "short"])?;
    let has_explicit = weekday.is_some() || era.is_some() || year.is_some() || month.is_some() || day.is_some() || day_period.is_some() || hour.is_some() || minute.is_some() || second.is_some() || fractional > 0 || time_zone_name.is_some();
    if (date_style.is_some() || time_style.is_some()) && has_explicit { return Err(err(ErrorKind::TypeError, "dateStyle/timeStyle cannot be combined with components")) }
    let (calendar, keep_ca) = calendar_name(parsed.keyword("ca"), calendar_option);
    let (numbering_system, keep_nu) = numbering_system_name(parsed.keyword("nu"), numbering_option);
    let mut resolved_locale = super::resolved_locale_id(&parsed);
    if parsed.keyword("ca").is_some() && !keep_ca { resolved_locale.remove_keyword("ca"); }
    if parsed.keyword("nu").is_some() && !keep_nu { resolved_locale.remove_keyword("nu"); }
    let use_default_date = date_style.is_none() && time_style.is_none() && !has_explicit;
    let has_time_style = time_style.is_some();
    let (weekday, era, year, month, day, hour, minute, second, fractional, time_zone_name) = if use_default_date {
        (None, None, Some("numeric".to_owned()), Some("numeric".to_owned()), Some("numeric".to_owned()), None, None, None, 0, None)
    } else if date_style.is_some() || time_style.is_some() {
        (None, None, None, None, None, None, None, None, 0, None)
    } else { (weekday, era, year, month, day, hour, minute, second, fractional, time_zone_name) };
    let has_hour = hour.is_some() || has_time_style;
    let locale_hour_cycle = match parsed.keyword("hc") {
        Some(value) => Some(value),
        None => { let language = parsed.language.as_str(); let h12 = matches!(language, "en" | "hi" | "ar" | "zh" | "ko"); Some(if h12 { "h12" } else { "h23" }.to_owned()) }
    };
    let (hour_cycle, hour12) = if !has_hour { (String::new(), false) }
        else if let Some(flag) = hour12_option { if flag { let cycle = if parsed.language == "ja" { "h11" } else { "h12" }; (cycle.to_owned(), true) } else { ("h23".to_owned(), false) } }
        else if let Some(cycle) = hour_cycle_option.clone().or(locale_hour_cycle.clone()) { let is12 = matches!(cycle.as_str(), "h11" | "h12"); (cycle, is12) }
        else { ("h12".to_owned(), true) };
    if has_hour && let Some(cycle) = parsed.keyword("hc") && hour_cycle_option.is_none() && hour12_option.is_none() {
        if cycle != hour_cycle { resolved_locale.remove_keyword("hc"); }
    } else if parsed.keyword("hc").is_some() { resolved_locale.remove_keyword("hc"); }
    if (hour_cycle_option.is_some() || hour12_option.is_some()) && parsed.keyword("hc").is_some() { resolved_locale.remove_keyword("hc"); }
    let config = Config { locale: resolved_locale.to_string(), calendar, numbering_system, time_zone, hour_cycle, hour12, has_hour, weekday: weekday.unwrap_or_default(), era: era.unwrap_or_default(), year: year.unwrap_or_default(), month: month.unwrap_or_default(), day: day.unwrap_or_default(), day_period: day_period.unwrap_or_default(), hour: hour.unwrap_or_default(), minute: minute.unwrap_or_default(), second: second.unwrap_or_default(), fractional, time_zone_name: time_zone_name.unwrap_or_default(), date_style: date_style.unwrap_or_default(), time_style: time_style.unwrap_or_default() };
    let proto = proto_for_call(vm, this, date_time_format_ctor, "DateTimeFormat")?;
    alloc_intl_instance(vm, proto, BRAND_DATE_TIME_FORMAT, &config.encode())
}

fn date_for_format(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    let millis = if value.is_undefined() { host.now_ms() }
        else if let Some(id) = value.as_object() && vm.heap.kind_of(id) == ObjectKind::Date { f64::from_bits(vm.heap.header(id).payload) }
        else { to_num(vm, value)? };
    if !millis.is_finite() { return Err(err(ErrorKind::RangeError, "invalid time value")) }
    Ok(date_math::time_clip(millis))
}
fn zone_offset_minutes(zone: &str) -> i64 {
    if zone.starts_with('+') || zone.starts_with('-') {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let parts: Vec<&str> = zone[1..].split(':').collect();
        let hours: i64 = parts[0].parse().unwrap_or(0); let minutes: i64 = parts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        return sign * (hours * 60 + minutes);
    }
    match zone {
        "America/Los_Angeles" => -480, "America/Denver" => -420, "America/Chicago" => -360,
        "America/New_York" | "America/Toronto" => -300, "Europe/London" | "UTC" | "GMT" => 0,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Rome" | "Europe/Madrid" => 60, "Europe/Moscow" => 180,
        "Asia/Kolkata" | "Asia/Calcutta" => 330, "Asia/Shanghai" | "Asia/Singapore" | "Asia/Hong_Kong" | "Asia/Taipei" => 480,
        "Asia/Tokyo" | "Asia/Seoul" => 540, "Asia/Dubai" => 240, "Australia/Sydney" => 600, _ => 0,
    }
}
#[derive(Clone, Copy)] struct DateParts { weekday: usize, year: i64, month: usize, day: usize, hour: usize, minute: usize, second: usize, millis: usize }
fn local_components(config: &Config, time: f64) -> DateParts {
    let t = time + zone_offset_minutes(&config.time_zone) as f64 * 60_000.0;
    DateParts { weekday: date_math::week_day(t) as usize, year: date_math::year_from_time(t) as i64, month: date_math::month_from_time(t) as usize, day: date_math::date_from_time(t) as usize, hour: date_math::hour_from_time(t) as usize, minute: date_math::min_from_time(t) as usize, second: date_math::sec_from_time(t) as usize, millis: date_math::ms_from_time(t) as usize }
}
fn localize(text: &str, system: &str) -> String {
    const DIGIT_MAP: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ taml=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩";
    let mut map: Vec<char> = "0123456789".chars().collect();
    let prefix = format!("{system}=");
    for entry in DIGIT_MAP.split_ascii_whitespace() { if let Some(rest) = entry.strip_prefix(&prefix) && rest.chars().count() == 10 { map = rest.chars().collect(); break } }
    text.chars().map(|ch| if ch.is_ascii_digit() { map[(ch as u8 - b'0') as usize] } else { ch }).collect()
}
const MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const MONTHS_LONG: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_LONG: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
fn day_period(hour: usize, style: &str) -> &'static str {
    let (period, narrow) = if hour < 5 { ("in the morning", "in the morning") }
        else if hour < 6 { ("noon", "n") }
        else if hour < 12 { ("in the afternoon", "in the afternoon") }
        else if hour < 18 { ("in the evening", "in the evening") }
        else { ("at night", "at night") };
    if style == "narrow" { narrow } else { period }
}
fn hour_display(hour: usize, config: &Config) -> (usize, Option<&'static str>) {
    if config.hour12 { let h = if hour.is_multiple_of(12) { 12 } else { hour % 12 }; let marker = if hour < 12 { "AM" } else { "PM" }; (h, Some(marker)) }
    else { (hour, None) }
}
fn pad2(value: usize) -> String { format!("{value:02}") }

fn format_date_parts(config: &Config, parts: DateParts) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| { out.push((kind.to_owned(), text)); };
    if !config.date_style.is_empty() {
        match config.date_style.as_str() {
            "full" => {
                push(&mut out, "weekday", WEEKDAYS_LONG[parts.weekday].to_owned()); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "month", MONTHS_LONG[parts.month].to_owned()); push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.day.to_string())); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&parts.year.to_string()));
            }
            "long" | "medium" => {
                push(&mut out, "month", MONTHS_LONG[parts.month].to_owned()); push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.day.to_string())); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&parts.year.to_string()));
            }
            _ => {
                let month = (parts.month + 1).to_string(); push(&mut out, "month", localize_text(&month)); push(&mut out, "literal", "/".to_owned());
                push(&mut out, "day", localize_text(&parts.day.to_string())); push(&mut out, "literal", "/".to_owned());
                let two = format!("{:02}", parts.year.rem_euclid(100)); push(&mut out, "year", localize_text(&two));
            }
        }
        return out;
    }
    let mut date_written = false;
    if !config.weekday.is_empty() {
        let name = match config.weekday.as_str() { "long" => WEEKDAYS_LONG[parts.weekday], "narrow" => &WEEKDAYS_LONG[parts.weekday][..1], _ => WEEKDAYS_SHORT[parts.weekday] };
        push(&mut out, "weekday", name.to_owned()); date_written = true;
    }
    if !config.era.is_empty() { if date_written { push(&mut out, "literal", " ".to_owned()); } push(&mut out, "era", "AD".to_owned()); date_written = true; }
    let has_year = !config.year.is_empty(); let has_month = !config.month.is_empty(); let has_day = !config.day.is_empty();
    if has_month && has_day && !has_year && config.day != "2-digit" {
        push(&mut out, "month", localize_text(&(parts.month + 1).to_string())); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "day", localize_text(&parts.day.to_string())); return out;
    }
    if has_year && has_month && has_day && matches!(config.month.as_str(), "numeric" | "2-digit") {
        push(&mut out, "month", localize_text(&(parts.month + 1).to_string())); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "day", localize_text(&parts.day.to_string())); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "year", localize_text(&parts.year.to_string())); return out;
    }
    if has_month && !matches!(config.month.as_str(), "numeric" | "2-digit") {
        let name = match config.month.as_str() { "long" => MONTHS_LONG[parts.month].to_owned(), "narrow" => MONTHS_LONG[parts.month][..1].to_owned(), _ => MONTHS_SHORT[parts.month].to_owned() };
        if date_written { push(&mut out, "literal", " ".to_owned()); }
        push(&mut out, "month", name);
        if has_day { push(&mut out, "literal", " ".to_owned()); push(&mut out, "day", localize_text(&parts.day.to_string())); }
        if has_year { push(&mut out, "literal", ", ".to_owned()); push(&mut out, "year", localize_text(&parts.year.to_string())); }
    } else {
        if has_month { if date_written { push(&mut out, "literal", " ".to_owned()); } push(&mut out, "month", localize_text(&(parts.month + 1).to_string())); date_written = true; }
        if has_day { if date_written { push(&mut out, "literal", " ".to_owned()); } push(&mut out, "day", localize_text(&parts.day.to_string())); date_written = true; }
        if has_year {
            if date_written { push(&mut out, "literal", " ".to_owned()); }
            let year = if config.year == "2-digit" { format!("{:02}", parts.year.rem_euclid(100)) } else { parts.year.to_string() };
            push(&mut out, "year", localize_text(&year));
        }
    }
    out
}

fn format_time_parts(config: &Config, parts: DateParts) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| { out.push((kind.to_owned(), text)); };
    let mut wrote = false;
    let time_style = config.time_style.as_str();
    let need_hour = !time_style.is_empty() || !config.hour.is_empty();
    let need_minute = !time_style.is_empty() || !config.minute.is_empty();
    let need_second = matches!(time_style, "medium" | "long" | "full") || !config.second.is_empty() || config.fractional > 0;
    if need_hour {
        let (h, marker) = hour_display(parts.hour, config);
        let hour_text = if config.hour == "2-digit" || (!time_style.is_empty() && !config.hour12) { pad2(h) } else { h.to_string() };
        push(&mut out, "hour", localize_text(&hour_text)); wrote = true;
        if need_minute { push(&mut out, "literal", ":".to_owned()); push(&mut out, "minute", localize_text(&pad2(parts.minute))); }
        if need_second { push(&mut out, "literal", ":".to_owned()); push(&mut out, "second", localize_text(&pad2(parts.second))); }
        if config.fractional > 0 {
            push(&mut out, "literal", ".".to_owned()); let digits = format!("{:03}", parts.millis);
            push(&mut out, "fractionalSecond", localize_text(&digits[..config.fractional as usize]));
        }
        if let Some(marker) = marker {
            push(&mut out, "literal", " ".to_owned());
            let value = if !config.day_period.is_empty() { day_period(parts.hour, &config.day_period) } else { marker };
            push(&mut out, "dayPeriod", value.to_owned());
        } else if !config.day_period.is_empty() && time_style.is_empty() {
            push(&mut out, "literal", " ".to_owned()); push(&mut out, "dayPeriod", day_period(parts.hour, &config.day_period).to_owned());
        }
    } else if !config.day_period.is_empty() && time_style.is_empty() { push(&mut out, "dayPeriod", day_period(parts.hour, &config.day_period).to_owned()); wrote = true; }
    else if !config.minute.is_empty() {
        if need_second {
            push(&mut out, "minute", localize_text(&pad2(parts.minute))); push(&mut out, "literal", ":".to_owned());
            push(&mut out, "second", localize_text(&pad2(parts.second)));
            if config.fractional > 0 {
                push(&mut out, "literal", ".".to_owned()); let digits = format!("{:03}", parts.millis);
                push(&mut out, "fractionalSecond", localize_text(&digits[..config.fractional as usize]));
            }
        } else { push(&mut out, "minute", localize_text(&parts.minute.to_string())); }
        wrote = true;
    } else if !config.second.is_empty() { push(&mut out, "second", localize_text(&pad2(parts.second))); wrote = true; }
    if time_style == "full" || time_style == "long" || !config.time_zone_name.is_empty() {
        let name = if config.time_zone_name == "longOffset" || time_style == "full" || config.time_zone_name == "long" { time_zone_long(&config.time_zone) } else { time_zone_short(&config.time_zone) };
        if wrote { push(&mut out, "literal", " ".to_owned()); }
        push(&mut out, "timeZoneName", name);
    }
    out
}
fn time_zone_short(zone: &str) -> String { if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" { "UTC".to_owned() } else { zone.rsplit('/').next().unwrap_or(zone).to_owned() } }
fn time_zone_long(zone: &str) -> String { if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" { "Coordinated Universal Time".to_owned() } else { time_zone_short(zone) } }

fn format_config_parts(vm: &mut Vm, host: Host<'_>, config: &Config, value: Value) -> R<Vec<(String, String)>> {
    let time = date_for_format(vm, host, value)?; let parts = local_components(config, time); let mut out: Vec<(String, String)> = Vec::new();
    if !config.date_style.is_empty() || !config.time_style.is_empty() {
        if !config.date_style.is_empty() { out.extend(format_date_parts(config, parts)); }
        if !config.time_style.is_empty() { if !out.is_empty() { out.push(("literal".to_owned(), ", ".to_owned())); } out.extend(format_time_parts(config, parts)); }
        return Ok(out);
    }
    let date_parts = format_date_parts(config, parts); let time_parts = format_time_parts(config, parts);
    let has_date = !config.weekday.is_empty() || !config.era.is_empty() || !config.year.is_empty() || !config.month.is_empty() || !config.day.is_empty();
    if has_date && !time_parts.is_empty() { out.extend(date_parts); out.push(("literal".to_owned(), ", ".to_owned())); out.extend(time_parts); }
    else if has_date { out.extend(date_parts); } else { out.extend(time_parts); }
    Ok(out)
}
fn join_parts(parts: &[(String, String)]) -> String { parts.iter().map(|(_, text)| text.as_str()).collect() }
fn dtf_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?; Ok(sval(vm, &join_parts(&parts)))
}
fn format_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?;
    make_bound_function(vm, id, BOUND_SLOT, dtf_format_call, this, "", 1)
}
fn format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?; parts_to_array(vm, parts)
}
fn parts_to_array(vm: &mut Vm, parts: Vec<(String, String)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let type_value = sval(vm, &kind); vm.root_temp(type_value); super::set_data_prop(vm, object, "type", type_value)?;
            let value_value = sval(vm, &text); vm.root_temp(value_value); super::set_data_prop(vm, object, "value", value_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let start = date_for_format(vm, host, arg(args, 0))?; let end = date_for_format(vm, host, arg(args, 1))?;
    if start == end { return dtf_format_call(vm, host, this, &[Value::from_number(start)]) }
    let (low, high) = if start <= end { (start, end) } else { (end, start) };
    let first = format_config_parts(vm, host, &config, Value::from_number(low))?;
    let second = format_config_parts(vm, host, &config, Value::from_number(high))?;
    Ok(sval(vm, &format!("{} – {}", join_parts(&first), join_parts(&second))))
}
fn format_range_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let start = date_for_format(vm, host, arg(args, 0))?; let end = date_for_format(vm, host, arg(args, 1))?;
    let (low, high) = if start <= end { (start, end) } else { (end, start) };
    let mut parts = format_config_parts(vm, host, &config, Value::from_number(low))?;
    if start != end { parts.push(("shared".to_owned(), " – ".to_owned())); parts.extend(format_config_parts(vm, host, &config, Value::from_number(high))?); }
    parts_to_array(vm, parts)
}
fn resolved_options(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            if text.is_empty() { return Ok(()) }
            let value = sval(vm, text); vm.root_temp(value); super::set_data_prop(vm, object, name, value)
        };
        put(vm, "locale", &config.locale)?; put(vm, "calendar", &config.calendar)?; put(vm, "numberingSystem", &config.numbering_system)?; put(vm, "timeZone", &config.time_zone)?;
        if config.has_hour {
            put(vm, "hourCycle", &config.hour_cycle)?;
            super::set_data_prop(vm, object, "hour12", if config.hour12 { Value::TRUE } else { Value::FALSE })?;
        }
        put(vm, "weekday", &config.weekday)?; put(vm, "era", &config.era)?; put(vm, "year", &config.year)?; put(vm, "month", &config.month)?; put(vm, "day", &config.day)?;
        put(vm, "dayPeriod", &config.day_period)?; put(vm, "hour", &config.hour)?; put(vm, "minute", &config.minute)?; put(vm, "second", &config.second)?;
        if config.fractional > 0 { super::set_data_prop(vm, object, "fractionalSecondDigits", Value::from_i32(config.fractional as i32))?; }
        put(vm, "timeZoneName", &config.time_zone_name)?; put(vm, "dateStyle", &config.date_style)?; put(vm, "timeStyle", &config.time_style)?;
        Ok(object)
    })
}
fn supported_locales_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let supported: Vec<String> = requested.into_iter().filter(|tag| tag.split('-').next() != Some("zxx")).collect();
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(supported.len());
        for tag in supported { let value = sval(vm, &tag); vm.root_temp(value); values.push(value); }
        make_array_owned(vm, values)
    })
}
pub(super) fn install(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); let proto_value = Value::from_object(proto); vm.root_temp(proto_value);
    let ctor = install_constructor(vm, intl, "DateTimeFormat", date_time_format_ctor, proto, 0);
    super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "resolvedOptions", resolved_options, 0);
    add_method(vm, pv, "formatToParts", format_to_parts, 1);
    add_method(vm, pv, "formatRange", format_range, 2);
    add_method(vm, pv, "formatRangeToParts", format_range_to_parts, 2);
    crate::builtins::object::add_accessor(vm, proto_value, "format", Some(format_getter), None);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1);
    super::define_to_string_tag(vm, proto, "Intl.DateTimeFormat");
}
