// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DateTimeFormat`, formatting, parts, and resolved options.

use super::{BRAND_DATE_TIME_FORMAT, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, brand_state, canonicalize_locale_list, canonicalize_tag, canonicalize_uvalue, define_hidden, finish_instance, get_option_bool, get_option_enum, get_option_number, get_option_string, hidden_value, install_constructor, join_fields, make_array_owned, make_native, new_object, object_proto, options_object, receiver_for_call, sorted_list, split_fields, CALENDARS, NUMBERING_SYSTEMS};
use crate::builtins::date_math;
#[cfg(feature = "temporal")]
use crate::builtins::temporal;
use crate::builtins::{R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::value::Value;
use crate::vm::Vm;

#[derive(Clone, Debug)]
struct Config { locale: String, calendar: String, numbering_system: String, time_zone: String, hour_cycle: String, hour12: bool, has_hour: bool, weekday: String, era: String, year: String, month: String, day: String, day_period: String, hour: String, minute: String, second: String, fractional: u32, time_zone_name: String, date_style: String, time_style: String, default_date: bool, hour12_opt: String, hour_cycle_opt: String }

impl Config {
    fn encode(&self) -> String {
        join_fields(&[self.locale.clone(), self.calendar.clone(), self.numbering_system.clone(), self.time_zone.clone(), self.hour_cycle.clone(), self.hour12.to_string(), self.has_hour.to_string(), self.weekday.clone(), self.era.clone(), self.year.clone(), self.month.clone(), self.day.clone(), self.day_period.clone(), self.hour.clone(), self.minute.clone(), self.second.clone(), self.fractional.to_string(), self.time_zone_name.clone(), self.date_style.clone(), self.time_style.clone(), self.default_date.to_string(), self.hour12_opt.clone(), self.hour_cycle_opt.clone()])
    }
    fn decode(text: &str) -> Self {
        let fields = split_fields(text); let get = |index: usize| fields.get(index).cloned().unwrap_or_default();
        Config { locale: get(0), calendar: get(1), numbering_system: get(2), time_zone: get(3), hour_cycle: get(4), hour12: get(5) == "true", has_hour: get(6) == "true", weekday: get(7), era: get(8), year: get(9), month: get(10), day: get(11), day_period: get(12), hour: get(13), minute: get(14), second: get(15), fractional: get(16).parse().unwrap_or(0), time_zone_name: get(17), date_style: get(18), time_style: get(19), default_date: get(20) == "true", hour12_opt: get(21), hour_cycle_opt: get(22) }
    }
}

fn valid_type_value(value: &str) -> bool { !value.is_empty() && value.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())) }

const TZ_CASE_EXCEPTIONS: &str = "America/Port-au-Prince CET EET EST HST MET MST WET Africa/Dar_es_Salaam America/Argentina/ComodRivadavia America/Knox_IN America/Port_of_Spain Antarctica/DumontDUrville Antarctica/McMurdo Australia/ACT Australia/LHI Australia/NSW Brazil/DeNoronha Chile/EasterIsland Europe/Isle_of_Man GB-Eire GMT+0 GMT-0 GMT0 Greenwich Kwajalein Mexico/BajaNorte Mexico/BajaSur NZ-CHAT Navajo PRC ROC ROK US/Alaska US/Aleutian US/Arizona US/Central US/East-Indiana US/Eastern US/Hawaii US/Indiana-Starke US/Michigan US/Mountain US/Pacific US/Samoa";
fn canonical_time_zone(input: &str) -> Option<String> {
    if input.is_empty() || !input.is_ascii() { return None }
    let bytes = input.as_bytes();
    if bytes[0] == b'+' || bytes[0] == b'-' {
        let digits = &input[1..];
        let (hours, minutes) = match digits.len() { 2 => (&digits[..2], "00"), 4 => (&digits[..2], &digits[2..]), 5 if digits.as_bytes()[2] == b':' => (&digits[..2], &digits[3..]), _ => return None };
        if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) { return None }
        let hour: u32 = hours.parse().ok()?; let minute: u32 = minutes.parse().ok()?;
        if hour > 23 || minute > 59 { return None }
        if hour == 0 && minute == 0 { return Some("+00:00".to_owned()) }
        return Some(format!("{}{hour:02}:{minute:02}", bytes[0] as char));
    }
    if let Some(found) = TZ_CASE_EXCEPTIONS.split_ascii_whitespace().find(|entry| entry.eq_ignore_ascii_case(input)) { return Some(found.to_owned()) }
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

fn supported_calendar(raw: &str) -> Option<String> {
    let canonical = canonicalize_uvalue("ca", raw);
    let resolved = match canonical.as_str() {
        "islamic" | "islamic-rgsa" => "islamic-civil",
        other if sorted_list(CALENDARS).contains(&other) => other, _ => return None,
    };
    Some(resolved.to_owned())
}
fn calendar_name(locale_ca: Option<String>, option: Option<String>) -> (String, bool) {
    let ext = locale_ca.as_deref().and_then(supported_calendar);
    if let Some(option) = option && let Some(chosen) = supported_calendar(&option) {
        let keep = ext.as_deref() == Some(chosen.as_str());
        return (chosen, keep)
    }
    if let Some(ext) = ext { return (ext, true) }
    ("gregory".to_owned(), false)
}
fn numbering_system_name(locale_nu: Option<String>, option: Option<String>) -> (String, bool) {
    if let Some(option) = option && sorted_list(NUMBERING_SYSTEMS).contains(&option.as_str()) {
        let keep = locale_nu.as_deref() == Some(option.as_str());
        return (option, keep)
    }
    if let Some(ext) = locale_nu && sorted_list(NUMBERING_SYSTEMS).contains(&ext.as_str()) { return (ext, true) }
    ("latn".to_owned(), false)
}
fn default_numbering_system(language: &str) -> &'static str {
    match language { "ar" => "arab", "fa" | "ur" => "arabext", "th" => "thai", _ => "latn" }
}

fn date_time_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, date_time_format_ctor, "DateTimeFormat", true)?;
    let config = build_config(vm, host, arg(args, 0), arg(args, 1))?;
    finish_instance(vm, receiver, BRAND_DATE_TIME_FORMAT, &config.encode())
}

fn build_config(vm: &mut Vm, host: Host<'_>, locales_value: Value, options_value: Value) -> R<Config> {
    let locales = canonicalize_locale_list(vm, host, locales_value)?;
    let options = options_object(vm, options_value)?;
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
    let has_numbering_option = numbering_option.is_some();
    let (mut numbering_system, keep_nu) = numbering_system_name(parsed.keyword("nu"), numbering_option);
    if !keep_nu && !has_numbering_option { numbering_system = default_numbering_system(&parsed.language).to_owned(); }
    let mut resolved_locale = super::resolved_locale_id(&parsed);
    resolved_locale.keywords.retain(|(key, _)| matches!(key.as_str(), "ca" | "nu" | "hc"));
    if parsed.keyword("ca").is_some() && !keep_ca { resolved_locale.remove_keyword("ca"); }
    if parsed.keyword("nu").is_some() && !keep_nu { resolved_locale.remove_keyword("nu"); }
    let use_default_date = date_style.is_none() && time_style.is_none() && !has_explicit;
    let default_date = use_default_date;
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
    if hour12_option.is_some() {
        resolved_locale.remove_keyword("hc");
    } else if let Some(option) = &hour_cycle_option {
        let keep = parsed.keyword("hc").as_deref() == Some(option.as_str()) && option == &hour_cycle;
        if !keep { resolved_locale.remove_keyword("hc"); }
    } else if has_hour && let Some(cycle) = parsed.keyword("hc") && cycle != hour_cycle {
        resolved_locale.remove_keyword("hc");
    }
    let hour12_opt = hour12_option.map(|flag| flag.to_string()).unwrap_or_default();
    let hour_cycle_opt = hour_cycle_option.clone().unwrap_or_default();
    Ok(Config { locale: resolved_locale.to_string(), calendar, numbering_system, time_zone, hour_cycle, hour12, has_hour, weekday: weekday.unwrap_or_default(), era: era.unwrap_or_default(), year: year.unwrap_or_default(), month: month.unwrap_or_default(), day: day.unwrap_or_default(), day_period: day_period.unwrap_or_default(), hour: hour.unwrap_or_default(), minute: minute.unwrap_or_default(), second: second.unwrap_or_default(), fractional, time_zone_name: time_zone_name.unwrap_or_default(), date_style: date_style.unwrap_or_default(), time_style: time_style.unwrap_or_default(), default_date, hour12_opt, hour_cycle_opt })
}

fn date_for_format(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    let millis = if value.is_undefined() { host.now_ms() }
        else if let Some(id) = value.as_object() && vm.heap.kind_of(id) == ObjectKind::Date { f64::from_bits(vm.heap.header(id).payload) }
        else { to_num(vm, value)? };
    if !millis.is_finite() { return Err(err(ErrorKind::RangeError, "invalid time value")) }
    let clipped = date_math::time_clip(millis);
    if !clipped.is_finite() { return Err(err(ErrorKind::RangeError, "invalid time value")) }
    Ok(clipped)
}
fn zone_offset_minutes(zone: &str) -> i64 {
    if zone.starts_with('+') || zone.starts_with('-') {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let parts: Vec<&str> = zone[1..].split(':').collect();
        let hours: i64 = parts[0].parse().unwrap_or(0); let minutes: i64 = parts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        return sign * (hours * 60 + minutes);
    }
    if let Some(rest) = zone.strip_prefix("Etc/GMT") && let Ok(hours) = rest.parse::<i64>() { return -hours * 60 }
    match zone {
        "America/Los_Angeles" => -480, "America/Vancouver" => -420, "America/Denver" => -420, "America/Chicago" => -360,
        "America/New_York" | "America/Toronto" => -300, "Europe/London" | "UTC" | "GMT" => 0,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Rome" | "Europe/Madrid" => 60, "Europe/Moscow" => 180,
        "Asia/Kolkata" | "Asia/Calcutta" => 330, "Asia/Shanghai" | "Asia/Singapore" | "Asia/Hong_Kong" | "Asia/Taipei" => 480,
        "Asia/Tokyo" | "Asia/Seoul" => 540, "Asia/Dubai" => 240, "Australia/Sydney" => 600, _ => 0,
    }
}
#[derive(Clone, Copy)] struct DateParts { weekday: usize, year: i64, month: usize, day: usize, hour: usize, minute: usize, second: usize, millis: usize, cal_year: i64, cal_era_year: i64, cal_month: usize, cal_day: usize, cal_month_code: usize, cal_leap: bool }
fn local_components(config: &Config, time: f64) -> DateParts {
    let t = time + zone_offset_minutes(&config.time_zone) as f64 * 60_000.0;
    let year = date_math::year_from_time(t) as i64; let month = date_math::month_from_time(t) as usize; let day = date_math::date_from_time(t) as usize;
    let parts = DateParts { weekday: date_math::week_day(t) as usize, year, month, day, hour: date_math::hour_from_time(t) as usize, minute: date_math::min_from_time(t) as usize, second: date_math::sec_from_time(t) as usize, millis: date_math::ms_from_time(t) as usize, cal_year: year, cal_era_year: if year <= 0 { 1 - year } else { year }, cal_month: month + 1, cal_day: day, cal_month_code: month + 1, cal_leap: false };
    convert_calendar_parts(&config.calendar, parts)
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
const ISLAMIC_MONTHS_SHORT: [&str; 12] = ["Muh.", "Saf.", "Rab. I", "Rab. II", "Jum. I", "Jum. II", "Raj.", "Sha.", "Ram.", "Shaw.", "Dhuʻl-Q.", "Dhuʻl-H."];
const ISLAMIC_MONTHS_LONG: [&str; 12] = ["Muharram", "Safar", "Rabiʻ I", "Rabiʻ II", "Jumada I", "Jumada II", "Rajab", "Shaʻban", "Ramadan", "Shawwal", "Dhuʻl-Qiʻdah", "Dhuʻl-Hijjah"];
const WEEKDAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAYS_LONG: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
fn month_name(calendar: &str, month: usize, style: &str) -> &'static str {
    let islamic = matches!(calendar, "islamic-civil" | "islamic-tbla" | "islamic-umalqura" | "islamic-rgsa");
    let index = month.min(11);
    if islamic {
        return if style == "long" || style == "narrow" { ISLAMIC_MONTHS_LONG[index] } else { ISLAMIC_MONTHS_SHORT[index] };
    }
    if style == "long" { MONTHS_LONG[index] } else if style == "narrow" { &MONTHS_LONG[index][..1] } else { MONTHS_SHORT[index] }
}
fn day_period(hour: usize, style: &str) -> &'static str {
    let (period, narrow) = if hour < 5 { ("in the morning", "in the morning") }
        else if hour < 6 { ("noon", "n") }
        else if hour < 12 { ("in the afternoon", "in the afternoon") }
        else if hour < 18 { ("in the evening", "in the evening") }
        else { ("at night", "at night") };
    if style == "narrow" { narrow } else { period }
}
fn hour_cycle_of(config: &Config) -> &str {
    if !config.hour_cycle.is_empty() { config.hour_cycle.as_str() } else if config.hour12 { "h12" } else { "h23" }
}
fn hour_display(hour: usize, config: &Config) -> (usize, Option<&'static str>) {
    match hour_cycle_of(config) {
        "h11" => (hour % 12, Some(if hour < 12 { "AM" } else { "PM" })),
        "h12" => { let h = hour % 12; (if h == 0 { 12 } else { h }, Some(if hour < 12 { "AM" } else { "PM" })) }
        "h24" => (if hour == 0 { 24 } else { hour }, None),
        _ => (hour, None),
    }
}
fn pad2(value: usize) -> String { format!("{value:02}") }

fn chinese_year_name(year: i64) -> String {
    const STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
    const BRANCHES: [char; 12] = ['子', '丑', '寅', '卯', '辰', '巳', '午', '未', '申', '酉', '戌', '亥'];
    let index = (year - 4).rem_euclid(60) as usize;
    format!("{}{}", STEMS[index % 10], BRANCHES[index % 12])
}
fn era_label(config: &Config, parts: DateParts) -> String {
    match config.calendar.as_str() {
        "chinese" | "dangi" => String::new(),
        "gregory" | "iso8601" => if parts.year <= 0 { "BC" } else { "AD" }.to_owned(),
        "ethiopic" => if parts.year <= 0 { "AA" } else { "AM" }.to_owned(),
        "buddhist" | "coptic" | "ethioaa" | "hebrew" | "indian" | "persian" => format!("{} era", config.calendar),
        _ => format!("Era{}", if parts.year <= 0 { 1 - parts.year } else { parts.year }),
    }
}
fn push_era(out: &mut Vec<(String, String)>, config: &Config, era_text: &str) {
    if config.era.is_empty() || era_text.is_empty() { return }
    if !out.is_empty() { out.push(("literal".to_owned(), " ".to_owned())); }
    out.push(("era".to_owned(), era_text.to_owned()));
}
fn hebrew_month_name(code: usize, leap: bool) -> &'static str {
    match (code, leap) {
        (1, _) => "Tishri", (2, _) => "Heshvan", (3, _) => "Kislev", (4, _) => "Tevet", (5, true) => "Adar I",
        (5, false) => "Shevat", (6, _) => "Adar", (7, _) => "Nisan", (8, _) => "Iyar", (9, _) => "Sivan",
        (10, _) => "Tamuz", (11, _) => "Av", (12, _) => "Elul", _ => "",
    }
}
fn lunisolar_month_text(parts: &DateParts) -> String {
    if parts.cal_leap { format!("{}bis", parts.cal_month_code) } else { parts.cal_month_code.to_string() }
}
fn calendar_month_name(config: &Config, parts: &DateParts, style: &str) -> String {
    match config.calendar.as_str() {
        "hebrew" => hebrew_month_name(parts.cal_month_code, parts.cal_leap).to_owned(),
        "chinese" | "dangi" => if style == "numeric" || style == "2-digit" { lunisolar_month_text(parts) } else { format!("Month {}", lunisolar_month_text(parts)) },
        calendar => month_name(calendar, parts.cal_month.saturating_sub(1).min(11), style).to_owned(),
    }
}
fn month_number_text(config: &Config, parts: &DateParts) -> String {
    match config.calendar.as_str() {
        "chinese" | "dangi" => lunisolar_month_text(parts),
        "hebrew" => hebrew_month_name(parts.cal_month_code, parts.cal_leap).to_owned(),
        _ => parts.cal_month.to_string(),
    }
}
fn year_text(config: &Config, parts: &DateParts) -> String {
    let display = parts.cal_era_year;
    if config.year == "2-digit" { format!("{:02}", display.rem_euclid(100)) } else { display.to_string() }
}
fn format_date_parts(config: &Config, parts: DateParts) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| { out.push((kind.to_owned(), text)); };
    let era_text = era_label(config, parts);
    let era_text = era_text.as_str();
    let chinese = matches!(config.calendar.as_str(), "chinese" | "dangi");
    if chinese && config.date_style.is_empty() && !config.year.is_empty() {
        let language = config.locale.split('-').next().unwrap_or("en");
        push(&mut out, "relatedYear", localize_text(&parts.cal_year.to_string()));
        if language == "zh" {
            push(&mut out, "yearName", chinese_year_name(parts.cal_year));
            push(&mut out, "literal", "年".to_owned());
        } else {
            push(&mut out, "literal", " ".to_owned());
            push(&mut out, "yearName", chinese_year_name(parts.cal_year));
        }
        let has_month = !config.month.is_empty(); let has_day = !config.day.is_empty();
        if has_month || has_day {
            push(&mut out, "literal", " ".to_owned());
            if has_month {
                let value = if config.month == "numeric" || config.month == "2-digit" { lunisolar_month_text(&parts) } else { calendar_month_name(config, &parts, &config.month) };
                push(&mut out, "month", localize_text(&value));
            }
            if has_day {
                if has_month { push(&mut out, "literal", "/".to_owned()); }
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            }
        }
        push_era(&mut out, config, era_text);
        return out;
    }
    if !config.date_style.is_empty() {
        match config.date_style.as_str() {
            "full" => {
                push(&mut out, "weekday", WEEKDAYS_LONG[parts.weekday].to_owned()); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "month", calendar_month_name(config, &parts, "long")); push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string())); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&year_text(config, &parts)));
            }
            "long" | "medium" => {
                push(&mut out, "month", calendar_month_name(config, &parts, if config.date_style == "long" { "long" } else { "short" })); push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string())); push(&mut out, "literal", ", ".to_owned());
                push(&mut out, "year", localize_text(&year_text(config, &parts)));
            }
            _ => {
                push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string())); push(&mut out, "literal", "/".to_owned());
                let two = format!("{:02}", parts.cal_era_year.rem_euclid(100)); push(&mut out, "year", localize_text(&two));
            }
        }
        return out;
    }
    let mut date_written = false;
    if !config.weekday.is_empty() {
        let name = match config.weekday.as_str() { "long" => WEEKDAYS_LONG[parts.weekday], "narrow" => &WEEKDAYS_LONG[parts.weekday][..1], _ => WEEKDAYS_SHORT[parts.weekday] };
        push(&mut out, "weekday", name.to_owned()); date_written = true;
    }
    let has_year = !config.year.is_empty(); let has_month = !config.month.is_empty(); let has_day = !config.day.is_empty();
    let month_is_name = has_month && (config.calendar == "hebrew" || !matches!(config.month.as_str(), "numeric" | "2-digit"));
    let numeric_month = !month_is_name;
    if has_month && has_day && !has_year && config.day != "2-digit" && config.calendar != "hebrew" {
        push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "day", localize_text(&parts.cal_day.to_string())); push_era(&mut out, config, era_text); return out;
    }
    if has_year && has_month && has_day && numeric_month {
        push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "day", localize_text(&parts.cal_day.to_string())); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "year", localize_text(&year_text(config, &parts))); push_era(&mut out, config, era_text); return out;
    }
    if has_year && has_month && !has_day && numeric_month {
        push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned());
        push(&mut out, "year", localize_text(&year_text(config, &parts))); push_era(&mut out, config, era_text); return out;
    }
    if month_is_name {
        let name = calendar_month_name(config, &parts, &config.month);
        if date_written { push(&mut out, "literal", " ".to_owned()); }
        push(&mut out, "month", name);
        if has_day { push(&mut out, "literal", " ".to_owned()); push(&mut out, "day", localize_text(&parts.cal_day.to_string())); }
        if has_year { push(&mut out, "literal", ", ".to_owned()); push(&mut out, "year", localize_text(&year_text(config, &parts))); }
    } else {
        if has_month { if date_written { push(&mut out, "literal", " ".to_owned()); } push(&mut out, "month", localize_text(&month_number_text(config, &parts))); date_written = true; }
        if has_day { if date_written { push(&mut out, "literal", " ".to_owned()); } push(&mut out, "day", localize_text(&parts.cal_day.to_string())); date_written = true; }
        if has_year {
            if date_written { push(&mut out, "literal", " ".to_owned()); }
            push(&mut out, "year", localize_text(&year_text(config, &parts)));
        }
    }
    push_era(&mut out, config, era_text);
    out
}

fn format_time_parts(config: &Config, parts: DateParts, include_zone: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let decimal_sep = if matches!(config.numbering_system.as_str(), "arab" | "arabext") { "\u{66b}" } else { "." };
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| { out.push((kind.to_owned(), text)); };
    let mut wrote = false;
    let time_style = config.time_style.as_str();
    let need_hour = !time_style.is_empty() || !config.hour.is_empty();
    let need_minute = !time_style.is_empty() || !config.minute.is_empty();
    let need_second = matches!(time_style, "medium" | "long" | "full") || !config.second.is_empty() || config.fractional > 0;
    if need_hour {
        let (h, marker) = hour_display(parts.hour, config);
        let two_digit = config.hour == "2-digit" || matches!(hour_cycle_of(config), "h23" | "h24");
        let hour_text = if two_digit { pad2(h) } else { h.to_string() };
        push(&mut out, "hour", localize_text(&hour_text)); wrote = true;
        if need_minute { push(&mut out, "literal", ":".to_owned()); push(&mut out, "minute", localize_text(&pad2(parts.minute))); }
        if need_second { push(&mut out, "literal", ":".to_owned()); push(&mut out, "second", localize_text(&pad2(parts.second))); }
        if config.fractional > 0 {
            push(&mut out, "literal", decimal_sep.to_owned()); let digits = format!("{:03}", parts.millis);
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
                push(&mut out, "literal", decimal_sep.to_owned()); let digits = format!("{:03}", parts.millis);
                push(&mut out, "fractionalSecond", localize_text(&digits[..config.fractional as usize]));
            }
        } else { push(&mut out, "minute", localize_text(&parts.minute.to_string())); }
        wrote = true;
    } else if !config.second.is_empty() { push(&mut out, "second", localize_text(&parts.second.to_string())); wrote = true; }
    else if config.fractional > 0 {
        let digits = format!("{:03}", parts.millis);
        push(&mut out, "fractionalSecond", localize_text(&digits[..config.fractional as usize]));
        wrote = true;
    }
    if include_zone && (time_style == "full" || time_style == "long" || !config.time_zone_name.is_empty()) {
        let name = if config.time_zone_name == "longOffset" || time_style == "full" || (time_style.is_empty() && config.time_zone_name == "long") { time_zone_long(&config.time_zone) } else { time_zone_short(&config.time_zone) };
        if wrote { push(&mut out, "literal", " ".to_owned()); }
        push(&mut out, "timeZoneName", name);
    }
    out
}
fn offset_zone_name(zone: &str) -> Option<String> {
    let sign_char = zone.chars().next()?;
    if sign_char != '+' && sign_char != '-' { return None }
    let parts: Vec<&str> = zone[1..].split(':').collect();
    let hours: i64 = parts.first().and_then(|value| value.parse().ok())?;
    let minutes: i64 = parts.get(1).and_then(|value| value.parse().ok()).unwrap_or(0);
    if hours == 0 && minutes == 0 { return Some("GMT".to_owned()) }
    if minutes == 0 { return Some(format!("GMT{sign_char}{hours}")) }
    Some(format!("GMT{sign_char}{hours}:{minutes:02}"))
}
fn time_zone_short(zone: &str) -> String {
    if let Some(name) = offset_zone_name(zone) { return name }
    if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" { "UTC".to_owned() }
    else if zone == "Asia/Calcutta" || zone == "Asia/Kolkata" { "Kolkata".to_owned() }
    else { match zone {
        "Europe/Vienna" | "Europe/Berlin" | "Europe/Paris" | "Europe/Rome" | "Europe/Madrid" => "CET".to_owned(),
        "America/New_York" | "America/Toronto" => "EST".to_owned(),
        "America/Los_Angeles" | "America/Vancouver" => "PST".to_owned(),
        _ => zone.rsplit('/').next().unwrap_or(zone).to_owned(),
    } }
}
fn time_zone_long(zone: &str) -> String {
    if let Some(name) = offset_zone_name(zone) { return if name == "GMT" { "Coordinated Universal Time".to_owned() } else { name } }
    if zone == "UTC" || zone.starts_with("Etc/") || zone == "GMT" { return "Coordinated Universal Time".to_owned() }
    match zone {
        "Europe/Vienna" | "Europe/Berlin" | "Europe/Paris" | "Europe/Rome" | "Europe/Madrid" => "Central European Standard Time".to_owned(),
        "America/New_York" | "America/Toronto" => "Eastern Standard Time".to_owned(),
        "America/Los_Angeles" | "America/Vancouver" => "Pacific Standard Time".to_owned(),
        _ => time_zone_short(zone),
    }
}

fn assemble_parts(config: &Config, parts: DateParts, include_zone: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if !config.date_style.is_empty() || !config.time_style.is_empty() {
        if !config.date_style.is_empty() { out.extend(format_date_parts(config, parts)); }
        if !config.time_style.is_empty() { if !out.is_empty() { out.push(("literal".to_owned(), ", ".to_owned())); } out.extend(format_time_parts(config, parts, include_zone)); }
        return out;
    }
    let date_parts = format_date_parts(config, parts); let time_parts = format_time_parts(config, parts, include_zone);
    let has_date = !config.weekday.is_empty() || !config.era.is_empty() || !config.year.is_empty() || !config.month.is_empty() || !config.day.is_empty();
    if has_date && !time_parts.is_empty() { out.extend(date_parts); out.push(("literal".to_owned(), ", ".to_owned())); out.extend(time_parts); }
    else if has_date { out.extend(date_parts); } else { out.extend(time_parts); }
    out
}
#[cfg_attr(not(feature = "temporal"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TemporalKind { Instant, Zoned, Date, Time, DateTime, YearMonth, MonthDay }
impl TemporalKind {
    fn is_plain(self) -> bool { !matches!(self, TemporalKind::Instant | TemporalKind::Zoned) }
}
#[cfg(feature = "temporal")]
fn temporal_kind(vm: &Vm, value: Value) -> Option<TemporalKind> {
    if temporal::instance_state(vm, value, temporal::TAG_INSTANT).is_some() { return Some(TemporalKind::Instant) }
    if temporal::instance_state(vm, value, temporal::TAG_ZONED).is_some() { return Some(TemporalKind::Zoned) }
    if temporal::instance_state(vm, value, temporal::TAG_DATE).is_some() { return Some(TemporalKind::Date) }
    if temporal::instance_state(vm, value, temporal::TAG_TIME).is_some() { return Some(TemporalKind::Time) }
    if temporal::instance_state(vm, value, temporal::TAG_DATETIME).is_some() { return Some(TemporalKind::DateTime) }
    if temporal::instance_state(vm, value, temporal::TAG_YEAR_MONTH).is_some() { return Some(TemporalKind::YearMonth) }
    if temporal::instance_state(vm, value, temporal::TAG_MONTH_DAY).is_some() { return Some(TemporalKind::MonthDay) }
    None
}
#[cfg(not(feature = "temporal"))]
fn temporal_kind(_vm: &Vm, _value: Value) -> Option<TemporalKind> { None }
#[cfg(feature = "temporal")]
fn parts_from_ymd(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8, millis: u16) -> DateParts {
    let days = date_math::make_day(f64::from(year), f64::from(month.saturating_sub(1)), f64::from(day)) as i64;
    let display = i64::from(year);
    DateParts { weekday: ((days + 4).rem_euclid(7)) as usize, year: display, month: usize::from(month.saturating_sub(1)), day: usize::from(day), hour: usize::from(hour), minute: usize::from(minute), second: usize::from(second), millis: usize::from(millis), cal_year: display, cal_era_year: if display <= 0 { 1 - display } else { display }, cal_month: usize::from(month), cal_day: usize::from(day), cal_month_code: usize::from(month), cal_leap: false }
}
#[cfg(feature = "temporal")]
fn temporal_parts(vm: &Vm, value: Value, kind: TemporalKind) -> Option<DateParts> {
    match kind {
        TemporalKind::Date => { let d = temporal::convert::read_date(vm, value).ok()?; Some(parts_from_ymd(d.year(), d.month(), d.day(), 0, 0, 0, 0)) }
        TemporalKind::Time => { let t = temporal::convert::read_time(vm, value).ok()?; Some(parts_from_ymd(1970, 1, 1, t.hour(), t.minute(), t.second(), t.millisecond())) }
        TemporalKind::DateTime => { let dt = temporal::convert::read_datetime(vm, value).ok()?; Some(parts_from_ymd(dt.year(), dt.month(), dt.day(), dt.hour(), dt.minute(), dt.second(), dt.millisecond())) }
        TemporalKind::YearMonth => { let ym = temporal::convert::read_year_month(vm, value).ok()?; Some(parts_from_ymd(ym.year(), ym.month(), 1, 0, 0, 0, 0)) }
        TemporalKind::MonthDay => { let md = temporal::convert::read_month_day(vm, value).ok()?; let m = md.month_code().as_str().trim_start_matches('M').trim_end_matches('L').parse::<u8>().unwrap_or(1); Some(parts_from_ymd(1972, m, md.day(), 0, 0, 0, 0)) }
        _ => None,
    }
}
#[cfg(not(feature = "temporal"))]
fn temporal_parts(_vm: &Vm, _value: Value, _kind: TemporalKind) -> Option<DateParts> { None }
#[cfg(feature = "temporal")]
fn epoch_milliseconds(vm: &Vm, value: Value) -> f64 {
    let ns = temporal::instance_state(vm, value, temporal::TAG_INSTANT).and_then(|s| s.parse::<i128>().ok()).unwrap_or(0);
    ns as f64 / 1_000_000.0
}
#[cfg(not(feature = "temporal"))]
fn epoch_milliseconds(_vm: &Vm, _value: Value) -> f64 { f64::NAN }
fn add_date_defaults(config: &mut Config) { config.year = "numeric".to_owned(); config.month = "numeric".to_owned(); config.day = "numeric".to_owned(); }
fn add_time_defaults(config: &mut Config) {
    config.hour = "numeric".to_owned(); config.minute = "numeric".to_owned(); config.second = "numeric".to_owned();
    let language = config.locale.split('-').next().unwrap_or("en");
    let cycle = if config.hour12_opt == "true" {
        if language == "ja" { "h11" } else { "h12" }
    } else if config.hour12_opt == "false" {
        "h23"
    } else if !config.hour_cycle_opt.is_empty() {
        config.hour_cycle_opt.as_str()
    } else if matches!(language, "en" | "hi" | "ar" | "zh" | "ko") {
        "h12"
    } else {
        "h23"
    };
    config.hour12 = matches!(cycle, "h11" | "h12"); config.hour_cycle = cycle.to_owned(); config.has_hour = true;
}
fn clear_time_fields(config: &mut Config) { config.day_period.clear(); config.hour.clear(); config.minute.clear(); config.second.clear(); config.fractional = 0; config.has_hour = false; config.hour12 = false; config.hour_cycle.clear(); }
fn prepare_temporal_config(config: &Config, kind: TemporalKind) -> R<Config> {
    let mut c = config.clone();
    let explicit = |c: &Config| !c.weekday.is_empty() || !c.year.is_empty() || !c.month.is_empty() || !c.day.is_empty() || !c.day_period.is_empty() || !c.hour.is_empty() || !c.minute.is_empty() || !c.second.is_empty() || c.fractional > 0;
    let original_explicit = explicit(&c);
    let has_date_style = !c.date_style.is_empty(); let has_time_style = !c.time_style.is_empty();
    match kind {
        TemporalKind::Instant => { if c.default_date { add_time_defaults(&mut c); } }
        TemporalKind::Zoned => { if c.default_date { add_time_defaults(&mut c); c.time_zone_name = "short".to_owned(); } }
        TemporalKind::DateTime => { c.time_zone_name.clear(); if c.default_date { add_time_defaults(&mut c); } }
        TemporalKind::Date => {
            if has_time_style && !has_date_style { return Err(err(ErrorKind::TypeError, "no overlap between PlainDate and timeStyle")) }
            clear_time_fields(&mut c); c.time_style.clear(); c.time_zone_name.clear();
        }
        TemporalKind::YearMonth => {
            if has_time_style && !has_date_style { return Err(err(ErrorKind::TypeError, "no overlap between PlainYearMonth and timeStyle")) }
            c.day.clear(); c.weekday.clear(); clear_time_fields(&mut c); c.time_style.clear(); c.time_zone_name.clear();
        }
        TemporalKind::MonthDay => {
            if has_time_style && !has_date_style { return Err(err(ErrorKind::TypeError, "no overlap between PlainMonthDay and timeStyle")) }
            c.year.clear(); c.era.clear(); c.weekday.clear(); clear_time_fields(&mut c); c.time_style.clear(); c.time_zone_name.clear();
        }
        TemporalKind::Time => {
            if has_date_style && !has_time_style { return Err(err(ErrorKind::TypeError, "no overlap between PlainTime and dateStyle")) }
            c.date_style.clear(); c.weekday.clear(); c.era.clear(); c.year.clear(); c.month.clear(); c.day.clear(); c.time_zone_name.clear();
            if c.default_date { add_time_defaults(&mut c); }
        }
    }
    let remaining = explicit(&c);
    if original_explicit && !remaining && c.date_style.is_empty() && c.time_style.is_empty() && c.time_zone_name.is_empty() {
        let has_era = !c.era.is_empty();
        if !(matches!(kind, TemporalKind::Zoned) && has_era) {
            return Err(err(ErrorKind::TypeError, "no overlap between options and Temporal object"))
        }
    }
    if !remaining && c.date_style.is_empty() && c.time_style.is_empty() {
        match kind {
            TemporalKind::Time => add_time_defaults(&mut c),
            TemporalKind::YearMonth => { c.year = "numeric".to_owned(); c.month = "numeric".to_owned(); }
            TemporalKind::MonthDay => { c.month = "numeric".to_owned(); c.day = "numeric".to_owned(); }
            TemporalKind::Date | TemporalKind::DateTime => add_date_defaults(&mut c),
            TemporalKind::Instant => { if !c.time_zone_name.is_empty() { add_date_defaults(&mut c); add_time_defaults(&mut c); } }
            TemporalKind::Zoned => {
                add_date_defaults(&mut c); add_time_defaults(&mut c);
                if c.time_zone_name.is_empty() { c.time_zone_name = "short".to_owned(); }
            }
        }
    }
    if !c.era.is_empty() && c.year.is_empty() && c.month.is_empty() && c.day.is_empty() && c.weekday.is_empty() && c.hour.is_empty() && c.minute.is_empty() && c.second.is_empty() && c.date_style.is_empty() && c.time_style.is_empty() {
        match kind {
            TemporalKind::Date | TemporalKind::DateTime => add_date_defaults(&mut c),
            TemporalKind::YearMonth => { c.year = "numeric".to_owned(); c.month = "numeric".to_owned(); }
            TemporalKind::MonthDay => { c.month = "numeric".to_owned(); c.day = "numeric".to_owned(); }
            TemporalKind::Time => add_time_defaults(&mut c),
            _ => {}
        }
    }
    Ok(c)
}
fn temporal_date_style_parts(config: &Config, kind: TemporalKind, parts: DateParts) -> Vec<(String, String)> {
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| { out.push((kind.to_owned(), text)); };
    let mut out = Vec::new();
    let display_year = parts.cal_era_year;
    let month_long = calendar_month_name(config, &parts, "long");
    let month_short = calendar_month_name(config, &parts, "short");
    match kind {
        TemporalKind::YearMonth => match config.date_style.as_str() {
            "full" | "long" => { push(&mut out, "month", month_long); push(&mut out, "literal", " ".to_owned()); push(&mut out, "year", localize_text(&display_year.to_string())); }
            "medium" => { push(&mut out, "month", month_short); push(&mut out, "literal", " ".to_owned()); push(&mut out, "year", localize_text(&display_year.to_string())); }
            _ => { push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned()); push(&mut out, "year", localize_text(&format!("{:02}", display_year.rem_euclid(100)))); }
        },
        TemporalKind::MonthDay => match config.date_style.as_str() {
            "full" | "long" => { push(&mut out, "month", month_long); push(&mut out, "literal", " ".to_owned()); push(&mut out, "day", localize_text(&parts.cal_day.to_string())); }
            "medium" => { push(&mut out, "month", month_short); push(&mut out, "literal", " ".to_owned()); push(&mut out, "day", localize_text(&parts.cal_day.to_string())); }
            _ => { push(&mut out, "month", localize_text(&month_number_text(config, &parts))); push(&mut out, "literal", "/".to_owned()); push(&mut out, "day", localize_text(&parts.cal_day.to_string())); }
        },
        _ => {}
    }
    out
}
#[cfg(feature = "temporal")]
fn convert_calendar_parts(calendar: &str, parts: DateParts) -> DateParts {
    if matches!(calendar, "gregory" | "iso8601") { return parts }
    let Ok(parsed) = temporal::calendar::parse_calendar(calendar) else { return parts };
    let Ok(iso) = temporal_rs::PlainDate::try_new_iso(parts.year as i32, u8::try_from(parts.month + 1).unwrap_or(1), u8::try_from(parts.day).unwrap_or(1)) else { return parts };
    let date = iso.with_calendar(parsed);
    let code = date.month_code(); let digits: String = code.as_str().chars().filter(|ch| ch.is_ascii_digit()).collect();
    let cal_month_code = digits.parse::<usize>().unwrap_or(usize::from(date.month()));
    DateParts { cal_year: i64::from(date.year()), cal_era_year: i64::from(date.era_year().unwrap_or(date.year())), cal_month: usize::from(date.month()), cal_day: usize::from(date.day()), cal_month_code, cal_leap: code.is_leap_month(), ..parts }
}
#[cfg(not(feature = "temporal"))]
fn convert_calendar_parts(_calendar: &str, parts: DateParts) -> DateParts { parts }
fn format_temporal_value(vm: &mut Vm, config: &Config, value: Value, kind: TemporalKind) -> R<(Vec<(String, String)>, f64)> {
    if matches!(kind, TemporalKind::Zoned) { return Err(err(ErrorKind::TypeError, "Temporal.ZonedDateTime is not supported")) }
    let prepared = prepare_temporal_config(config, kind)?;
    let (parts, key, include_zone) = if matches!(kind, TemporalKind::Instant | TemporalKind::Zoned) {
        let millis = epoch_milliseconds(vm, value);
        let parts = local_components(&prepared, millis);
        (parts, millis, true)
    } else {
        let parts = temporal_parts(vm, value, kind).ok_or_else(|| err(ErrorKind::TypeError, "invalid Temporal object"))?;
        let days = date_math::make_day(parts.year as f64, parts.month as f64, parts.day as f64) as i64;
        let key = days as f64 * 86_400_000.0 + parts.hour as f64 * 3_600_000.0 + parts.minute as f64 * 60_000.0 + parts.second as f64 * 1_000.0 + parts.millis as f64;
        (parts, key, false)
    };
    let out = if !prepared.date_style.is_empty() && matches!(kind, TemporalKind::YearMonth | TemporalKind::MonthDay) {
        temporal_date_style_parts(&prepared, kind, parts)
    } else {
        assemble_parts(&prepared, parts, include_zone && !kind.is_plain())
    };
    Ok((out, key))
}
fn check_temporal_range(vm: &mut Vm, start_value: Value, end_value: Value) -> R<()> {
    let start_kind = temporal_kind(vm, start_value); let end_kind = temporal_kind(vm, end_value);
    if (start_kind.is_some() || end_kind.is_some()) && start_kind != end_kind {
        if start_kind.is_none() { let _ = to_num(vm, start_value); }
        if end_kind.is_none() { let _ = to_num(vm, end_value); }
        return Err(err(ErrorKind::TypeError, "Temporal types must match"))
    }
    #[cfg(feature = "temporal")]
    if let (Some(start_kind), Some(end_kind)) = (start_kind, end_kind) {
        let start = temporal_calendar_identifier(vm, start_value, start_kind);
        let end = temporal_calendar_identifier(vm, end_value, end_kind);
        if let (Some(start), Some(end)) = (start, end) && start != end {
            return Err(err(ErrorKind::RangeError, "Temporal calendars must match"))
        }
    }
    Ok(())
}
fn format_config_parts(vm: &mut Vm, host: Host<'_>, config: &Config, value: Value) -> R<Vec<(String, String)>> {
    if let Some(kind) = temporal_kind(vm, value) {
        let (parts, _) = format_temporal_value(vm, config, value, kind)?;
        return Ok(parts);
    }
    let time = date_for_format(vm, host, value)?; let parts = local_components(config, time);
    Ok(assemble_parts(config, parts, true))
}
fn join_parts(parts: &[(String, String)]) -> String { parts.iter().map(|(_, text)| text.as_str()).collect() }
fn dtf_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?; Ok(sval(vm, &join_parts(&parts)))
}
const LAST_DTF_SLOT: crate::value::SymbolId = crate::value::SymbolId(0x4000_0002);
fn remember_format_target(vm: &mut Vm, value: Value) {
    if let Some(global) = vm.global_object {
        let atom = crate::atom::Atom::from_symbol(LAST_DTF_SLOT);
        let _ = crate::builtins::object::define_data(vm, global, atom, value, crate::shape::PropertyFlags::WRITABLE);
    }
}
fn last_format_target(vm: &Vm) -> Option<Value> {
    let global = vm.global_object?;
    crate::builtins::object::own_entry(vm, global, crate::atom::Atom::from_symbol(LAST_DTF_SLOT)).map(|entry| entry.value)
}
fn format_bound_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let dtf = if brand_state(vm, this, BRAND_DATE_TIME_FORMAT).is_ok() { this }
        else { last_format_target(vm).ok_or_else(|| err(ErrorKind::TypeError, "invalid receiver"))? };
    dtf_format_call(vm, host, dtf, args)
}
fn format_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?;
    remember_format_target(vm, this);
    if let Some(cached) = hidden_value(vm, id, BOUND_SLOT) && cached.as_object().is_some() { return Ok(cached); }
    let bound = make_native(vm, format_bound_call, "", 1);
    define_hidden(vm, id, BOUND_SLOT, bound)?;
    Ok(bound)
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
fn range_sourced_parts(config: &Config, start_parts: &[(String, String)], end_parts: &[(String, String)]) -> Vec<(String, String, &'static str)> {
    let mut out = Vec::new();
    if start_parts == end_parts {
        for (kind, text) in start_parts { out.push((kind.clone(), text.clone(), "shared")); }
        return out;
    }
    let month_name_pattern = config.date_style.is_empty() && config.time_style.is_empty() && !config.has_hour
        && config.weekday.is_empty() && config.era.is_empty() && !config.day.is_empty() && !config.year.is_empty()
        && matches!(config.month.as_str(), "short" | "long" | "narrow");
    if month_name_pattern && start_parts.len() == 5 && end_parts.len() == 5 {
        let same_year = start_parts[4].1 == end_parts[4].1;
        let same_month = start_parts[0].1 == end_parts[0].1;
        if same_year {
            let day_start = if same_month { 2 } else { 0 };
            if same_month { for (kind, text) in &start_parts[..2] { out.push((kind.clone(), text.clone(), "shared")); } }
            for (kind, text) in &start_parts[day_start..3] { out.push((kind.clone(), text.clone(), "startRange")); }
            out.push(("literal".to_owned(), " – ".to_owned(), "shared"));
            for (kind, text) in &end_parts[day_start..3] { out.push((kind.clone(), text.clone(), "endRange")); }
            for (kind, text) in &start_parts[3..] { out.push((kind.clone(), text.clone(), "shared")); }
            return out;
        }
    }
    for (kind, text) in start_parts { out.push((kind.clone(), text.clone(), "startRange")); }
    out.push(("literal".to_owned(), " – ".to_owned(), "shared"));
    for (kind, text) in end_parts { out.push((kind.clone(), text.clone(), "endRange")); }
    out
}
fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRange requires two dates")) }
    check_temporal_range(vm, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
    let sourced = range_sourced_parts(&config, &first, &second);
    Ok(sval(vm, &sourced.iter().map(|(_, text, _)| text.as_str()).collect::<String>()))
}
fn sourced_parts_to_array(vm: &mut Vm, parts: Vec<(String, String, &'static str)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, source) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let type_value = sval(vm, &kind); vm.root_temp(type_value); super::set_data_prop(vm, object, "type", type_value)?;
            let value_value = sval(vm, &text); vm.root_temp(value_value); super::set_data_prop(vm, object, "value", value_value)?;
            let source_value = sval(vm, source); vm.root_temp(source_value); super::set_data_prop(vm, object, "source", source_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn format_range_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DATE_TIME_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRangeToParts requires two dates")) }
    check_temporal_range(vm, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
    let sourced = range_sourced_parts(&config, &first, &second);
    sourced_parts_to_array(vm, sourced)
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
#[cfg(feature = "temporal")]
fn temporal_calendar_identifier(vm: &Vm, value: Value, kind: TemporalKind) -> Option<String> {
    match kind {
        TemporalKind::Date => temporal::convert::read_date(vm, value).ok().map(|date| date.calendar().identifier().to_owned()),
        TemporalKind::DateTime => temporal::convert::read_datetime(vm, value).ok().map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::YearMonth => temporal::convert::read_year_month(vm, value).ok().map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::MonthDay => temporal::convert::read_month_day(vm, value).ok().map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::Zoned => temporal::convert::read_zoned(vm, value).ok().map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::Instant | TemporalKind::Time => None,
    }
}
#[cfg(feature = "temporal")]
fn temporal_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(kind) = temporal_kind(vm, this) else { return Err(err(ErrorKind::TypeError, "not a Temporal object")) };
    let locales = arg(args, 0);
    let options = arg(args, 1);
    if kind == TemporalKind::Zoned && options.is_object() {
        let atom = vm.atoms.intern("timeZone");
        let value = crate::vm::get_property(vm, host, options, atom)?;
        if !value.is_undefined() { return Err(err(ErrorKind::TypeError, "timeZone is not allowed for ZonedDateTime")) }
    }
    let config = build_config(vm, host, locales, options)?;
    if let Some(calendar) = temporal_calendar_identifier(vm, this, kind) {
        let mismatch = match kind {
            TemporalKind::YearMonth | TemporalKind::MonthDay => calendar != config.calendar,
            _ => calendar != "iso8601" && calendar != config.calendar,
        };
        if mismatch { return Err(err(ErrorKind::RangeError, "calendar mismatch")) }
    }
    let style_conflict = match kind {
        TemporalKind::Date | TemporalKind::YearMonth | TemporalKind::MonthDay => !config.time_style.is_empty(),
        TemporalKind::Time => !config.date_style.is_empty(),
        _ => false,
    };
    if style_conflict { return Err(err(ErrorKind::TypeError, "dateStyle/timeStyle do not overlap Temporal object")) }
    if kind == TemporalKind::Zoned {
        let zdt = temporal::convert::read_zoned(vm, this)?;
        let mut prepared = prepare_temporal_config(&config, kind)?;
        prepared.time_zone = zdt.time_zone().identifier().map_err(temporal::error::temporal_error)?;
        let parts = parts_from_ymd(zdt.year(), zdt.month(), zdt.day(), zdt.hour(), zdt.minute(), zdt.second(), zdt.millisecond());
        let out = assemble_parts(&prepared, parts, true);
        return Ok(sval(vm, &join_parts(&out)))
    }
    let parts = format_config_parts(vm, host, &config, this)?;
    Ok(sval(vm, &join_parts(&parts)))
}
#[cfg(feature = "temporal")]
fn duration_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let _duration = temporal::convert::read_duration(vm, this)?;
    with_roots(vm, |vm| {
        let intl = super::get_global_value(vm, "Intl").ok_or_else(|| err(ErrorKind::Error, "Intl missing"))?;
        let ctor_atom = vm.atoms.intern("DurationFormat");
        let ctor = crate::vm::get_property(vm, host, intl, ctor_atom)?;
        let formatter = crate::vm::construct_value_inner(vm, host, ctor, &[arg(args, 0), arg(args, 1)])?;
        vm.root_temp(formatter);
        let format_atom = vm.atoms.intern("format");
        let format = crate::vm::get_property(vm, host, formatter, format_atom)?;
        vm.root_temp(format);
        vm.call_value(format, formatter, &[this], host)
    })
}
#[cfg(feature = "temporal")]
fn install_temporal_locale_string_overrides(vm: &mut Vm) {
    for name in ["PlainDate", "PlainDateTime", "PlainTime", "PlainYearMonth", "PlainMonthDay", "Instant", "ZonedDateTime"] {
        if let Ok(proto) = temporal::intrinsic_proto(vm, name) {
            temporal::add_method_len(vm, proto, "toLocaleString", temporal_to_locale_string, 0);
        }
    }
    if let Ok(proto) = temporal::intrinsic_proto(vm, "Duration") {
        temporal::add_method_len(vm, proto, "toLocaleString", duration_to_locale_string, 0);
    }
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
    #[cfg(feature = "temporal")]
    install_temporal_locale_string_overrides(vm);
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String { eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")) }
    #[test]
    fn date_time_format_ranges_and_temporal() {
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric',month:'short',day:'numeric'}).formatRange(new Date('2019-01-03T00:00:00Z'), new Date('2019-01-05T00:00:00Z'))"), "Jan 3 – 5, 2019");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'Pacific/Apia'}).format(new Temporal.PlainDate(2021, 8, 4))"), "8/4/2021");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeStyle:'long',timeZone:'America/Los_Angeles'}).format(new Temporal.PlainTime(2, 0))"), "2:00:00 AM");
        assert_eq!(eval("(function(){ try { new Intl.DateTimeFormat().format(new Temporal.ZonedDateTime(0n, 'UTC')); return 'no'; } catch(e) { return e.name; } })()"), "TypeError");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC'}).format(new Temporal.PlainDateTime(2021, 8, 4, 0, 30, 45))"), "8/4/2021, 12:30:45 AM");
    }
}
