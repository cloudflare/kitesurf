// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DateTimeFormat`, formatting, parts, and resolved options.

mod format;
mod methods;
mod temporal;

use self::methods::{
    format_getter, format_range, format_range_to_parts, format_to_parts, resolved_options,
    supported_locales_of,
};
use super::{
    BRAND_DATE_TIME_FORMAT, CALENDARS, DEFAULT_LOCALE, Host, NUMBERING_SYSTEMS, add_method,
    canonicalize_locale_list, canonicalize_tag, canonicalize_uvalue, finish_instance,
    get_option_bool, get_option_enum, get_option_number, get_option_string, install_constructor,
    join_fields, object_proto, options_object, receiver_for_call, sorted_list, split_fields,
};
use crate::builtins::date_math;
use crate::builtins::{R, arg, err, to_num};
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::value::Value;
use crate::vm::Vm;

#[derive(Clone, Debug)]
struct Config {
    locale: String,
    calendar: String,
    numbering_system: String,
    time_zone: String,
    hour_cycle: String,
    hour12: bool,
    has_hour: bool,
    weekday: String,
    era: String,
    year: String,
    month: String,
    day: String,
    day_period: String,
    hour: String,
    minute: String,
    second: String,
    fractional: u32,
    time_zone_name: String,
    date_style: String,
    time_style: String,
    default_date: bool,
    hour12_opt: String,
    hour_cycle_opt: String,
}

impl Config {
    fn encode(&self) -> String {
        join_fields(&[
            self.locale.clone(),
            self.calendar.clone(),
            self.numbering_system.clone(),
            self.time_zone.clone(),
            self.hour_cycle.clone(),
            self.hour12.to_string(),
            self.has_hour.to_string(),
            self.weekday.clone(),
            self.era.clone(),
            self.year.clone(),
            self.month.clone(),
            self.day.clone(),
            self.day_period.clone(),
            self.hour.clone(),
            self.minute.clone(),
            self.second.clone(),
            self.fractional.to_string(),
            self.time_zone_name.clone(),
            self.date_style.clone(),
            self.time_style.clone(),
            self.default_date.to_string(),
            self.hour12_opt.clone(),
            self.hour_cycle_opt.clone(),
        ])
    }
    fn decode(text: &str) -> Self {
        let fields = split_fields(text);
        let get = |index: usize| fields.get(index).cloned().unwrap_or_default();
        Config {
            locale: get(0),
            calendar: get(1),
            numbering_system: get(2),
            time_zone: get(3),
            hour_cycle: get(4),
            hour12: get(5) == "true",
            has_hour: get(6) == "true",
            weekday: get(7),
            era: get(8),
            year: get(9),
            month: get(10),
            day: get(11),
            day_period: get(12),
            hour: get(13),
            minute: get(14),
            second: get(15),
            fractional: get(16).parse().unwrap_or(0),
            time_zone_name: get(17),
            date_style: get(18),
            time_style: get(19),
            default_date: get(20) == "true",
            hour12_opt: get(21),
            hour_cycle_opt: get(22),
        }
    }
}

#[derive(Clone, Copy)]
struct DateParts {
    weekday: usize,
    year: i64,
    month: usize,
    day: usize,
    hour: usize,
    minute: usize,
    second: usize,
    millis: usize,
    cal_year: i64,
    cal_era_year: i64,
    cal_month: usize,
    cal_day: usize,
    cal_month_code: usize,
    cal_leap: bool,
}

fn valid_type_value(value: &str) -> bool {
    !value.is_empty()
        && value.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

const TZ_CASE_EXCEPTIONS: &str = "America/Port-au-Prince CET EET EST HST MET MST WET Africa/Dar_es_Salaam America/Argentina/ComodRivadavia America/Knox_IN America/Port_of_Spain Antarctica/DumontDUrville Antarctica/McMurdo Australia/ACT Australia/LHI Australia/NSW Brazil/DeNoronha Chile/EasterIsland Europe/Isle_of_Man GB-Eire GMT+0 GMT-0 GMT0 Greenwich Kwajalein Mexico/BajaNorte Mexico/BajaSur NZ-CHAT Navajo PRC ROC ROK US/Alaska US/Aleutian US/Arizona US/Central US/East-Indiana US/Eastern US/Hawaii US/Indiana-Starke US/Michigan US/Mountain US/Pacific US/Samoa";
fn canonical_time_zone(input: &str) -> Option<String> {
    if input.is_empty() || !input.is_ascii() {
        return None;
    }
    let bytes = input.as_bytes();
    if bytes[0] == b'+' || bytes[0] == b'-' {
        let digits = &input[1..];
        let (hours, minutes) = match digits.len() {
            2 => (&digits[..2], "00"),
            4 => (&digits[..2], &digits[2..]),
            5 if digits.as_bytes()[2] == b':' => (&digits[..2], &digits[3..]),
            _ => return None,
        };
        if !hours.bytes().all(|b| b.is_ascii_digit())
            || !minutes.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let hour: u32 = hours.parse().ok()?;
        let minute: u32 = minutes.parse().ok()?;
        if hour > 23 || minute > 59 {
            return None;
        }
        if hour == 0 && minute == 0 {
            return Some("+00:00".to_owned());
        }
        return Some(format!("{}{hour:02}:{minute:02}", bytes[0] as char));
    }
    if let Some(found) = TZ_CASE_EXCEPTIONS
        .split_ascii_whitespace()
        .find(|entry| entry.eq_ignore_ascii_case(input))
    {
        return Some(found.to_owned());
    }
    let lower = input.to_ascii_lowercase();
    let special = match lower.as_str() {
        "utc" => Some("UTC"),
        "gmt" => Some("GMT"),
        "etc/utc" => Some("Etc/UTC"),
        "etc/gmt" => Some("Etc/GMT"),
        "etc/gmt0" => Some("Etc/GMT0"),
        "etc/uct" => Some("Etc/UCT"),
        "universal" => Some("Universal"),
        "zulu" => Some("Zulu"),
        "w-su" => Some("W-SU"),
        "uct" => Some("UCT"),
        "nz" => Some("NZ"),
        "gb" => Some("GB"),
        "eire" => Some("Eire"),
        "cuba" => Some("Cuba"),
        "egypt" => Some("Egypt"),
        "hongkong" => Some("Hongkong"),
        "iceland" => Some("Iceland"),
        "iran" => Some("Iran"),
        "israel" => Some("Israel"),
        "jamaica" => Some("Jamaica"),
        "japan" => Some("Japan"),
        "libya" => Some("Libya"),
        "poland" => Some("Poland"),
        "portugal" => Some("Portugal"),
        "singapore" => Some("Singapore"),
        "turkey" => Some("Turkey"),
        "cst6cdt" => Some("CST6CDT"),
        "est5edt" => Some("EST5EDT"),
        "mst7mdt" => Some("MST7MDT"),
        "pst8pdt" => Some("PST8PDT"),
        _ => None,
    };
    if let Some(mapped) = special {
        return Some(mapped.to_owned());
    }
    if let Some(rest) = lower.strip_prefix("etc/gmt")
        && !rest.is_empty()
        && (rest.bytes().next() == Some(b'+') || rest.bytes().next() == Some(b'-'))
        && rest.len() <= 3
        && rest[1..].bytes().all(|b| b.is_ascii_digit())
    {
        return Some(format!("Etc/GMT{rest}"));
    }
    if !input.contains('/') {
        return None;
    }
    for part in input.split('/') {
        if part.is_empty()
            || part.len() > 14
            || part.starts_with('.')
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return None;
        }
    }
    let mixed = input.bytes().any(|b| b.is_ascii_lowercase())
        && input.bytes().any(|b| b.is_ascii_uppercase());
    if mixed {
        return Some(input.to_owned());
    }
    let mut out = String::new();
    for (part_index, part) in input.split('/').enumerate() {
        if part_index > 0 {
            out.push('/');
        }
        let mut start = true;
        for ch in part.chars() {
            if start {
                out.push(ch.to_ascii_uppercase());
                start = false;
            } else if matches!(ch, '_' | '-') {
                out.push(ch);
                start = true;
            } else {
                out.push(ch.to_ascii_lowercase());
            }
        }
    }
    Some(out)
}

fn supported_calendar(raw: &str) -> Option<String> {
    let canonical = canonicalize_uvalue("ca", raw);
    let resolved = match canonical.as_str() {
        "islamic" | "islamic-rgsa" => "islamic-civil",
        other if sorted_list(CALENDARS).contains(&other) => other,
        _ => return None,
    };
    Some(resolved.to_owned())
}
fn calendar_name(locale_ca: Option<String>, option: Option<String>) -> (String, bool) {
    let ext = locale_ca.as_deref().and_then(supported_calendar);
    if let Some(option) = option
        && let Some(chosen) = supported_calendar(&option)
    {
        let keep = ext.as_deref() == Some(chosen.as_str());
        return (chosen, keep);
    }
    if let Some(ext) = ext {
        return (ext, true);
    }
    ("gregory".to_owned(), false)
}
fn numbering_system_name(locale_nu: Option<String>, option: Option<String>) -> (String, bool) {
    if let Some(option) = option
        && sorted_list(NUMBERING_SYSTEMS).contains(&option.as_str())
    {
        let keep = locale_nu.as_deref() == Some(option.as_str());
        return (option, keep);
    }
    if let Some(ext) = locale_nu
        && sorted_list(NUMBERING_SYSTEMS).contains(&ext.as_str())
    {
        return (ext, true);
    }
    ("latn".to_owned(), false)
}
fn default_numbering_system(language: &str) -> &'static str {
    match language {
        "ar" => "arab",
        "fa" | "ur" => "arabext",
        "th" => "thai",
        _ => "latn",
    }
}

fn date_time_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, date_time_format_ctor, "DateTimeFormat", true)?;
    let config = build_config(vm, host, arg(args, 0), arg(args, 1))?;
    finish_instance(vm, receiver, BRAND_DATE_TIME_FORMAT, &config.encode())
}

fn build_config(
    vm: &mut Vm,
    host: Host<'_>,
    locales_value: Value,
    options_value: Value,
) -> R<Config> {
    let locales = canonicalize_locale_list(vm, host, locales_value)?;
    let options = options_object(vm, options_value)?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let calendar_option = match get_option_string(vm, host, options, "calendar")? {
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            if !valid_type_value(&lower) {
                return Err(err(ErrorKind::RangeError, "invalid calendar"));
            }
            Some(lower)
        }
        None => None,
    };
    let numbering_option = match get_option_string(vm, host, options, "numberingSystem")? {
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            if !valid_type_value(&lower) {
                return Err(err(ErrorKind::RangeError, "invalid numberingSystem"));
            }
            Some(lower)
        }
        None => None,
    };
    let hour12_option = get_option_bool(vm, host, options, "hour12")?;
    let hour_cycle_option = get_option_enum(
        vm,
        host,
        options,
        "hourCycle",
        &["h11", "h12", "h23", "h24"],
    )?;
    let time_zone_option = get_option_string(vm, host, options, "timeZone")?;
    let time_zone = match time_zone_option {
        Some(value) => canonical_time_zone(&value)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid time zone"))?,
        None => "UTC".to_owned(),
    };
    let weekday = get_option_enum(vm, host, options, "weekday", &["narrow", "short", "long"])?;
    let era = get_option_enum(vm, host, options, "era", &["narrow", "short", "long"])?;
    let year = get_option_enum(vm, host, options, "year", &["2-digit", "numeric"])?;
    let month = get_option_enum(
        vm,
        host,
        options,
        "month",
        &["2-digit", "numeric", "narrow", "short", "long"],
    )?;
    let day = get_option_enum(vm, host, options, "day", &["2-digit", "numeric"])?;
    let day_period = get_option_enum(vm, host, options, "dayPeriod", &["narrow", "short", "long"])?;
    let hour = get_option_enum(vm, host, options, "hour", &["2-digit", "numeric"])?;
    let minute = get_option_enum(vm, host, options, "minute", &["2-digit", "numeric"])?;
    let second = get_option_enum(vm, host, options, "second", &["2-digit", "numeric"])?;
    let fractional = get_option_number(vm, host, options, "fractionalSecondDigits", 1.0, 3.0)?
        .map_or(0, |value| value as u32);
    let time_zone_name = get_option_enum(
        vm,
        host,
        options,
        "timeZoneName",
        &[
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    )?;
    let _format_matcher =
        get_option_enum(vm, host, options, "formatMatcher", &["basic", "best fit"])?;
    let date_style = get_option_enum(
        vm,
        host,
        options,
        "dateStyle",
        &["full", "long", "medium", "short"],
    )?;
    let time_style = get_option_enum(
        vm,
        host,
        options,
        "timeStyle",
        &["full", "long", "medium", "short"],
    )?;
    let has_explicit = weekday.is_some()
        || era.is_some()
        || year.is_some()
        || month.is_some()
        || day.is_some()
        || day_period.is_some()
        || hour.is_some()
        || minute.is_some()
        || second.is_some()
        || fractional > 0
        || time_zone_name.is_some();
    if (date_style.is_some() || time_style.is_some()) && has_explicit {
        return Err(err(
            ErrorKind::TypeError,
            "dateStyle/timeStyle cannot be combined with components",
        ));
    }
    let (calendar, keep_ca) = calendar_name(parsed.keyword("ca"), calendar_option);
    let has_numbering_option = numbering_option.is_some();
    let (mut numbering_system, keep_nu) =
        numbering_system_name(parsed.keyword("nu"), numbering_option);
    if !keep_nu && !has_numbering_option {
        numbering_system = default_numbering_system(&parsed.language).to_owned();
    }
    let mut resolved_locale = super::resolved_locale_id(&parsed);
    resolved_locale
        .keywords
        .retain(|(key, _)| matches!(key.as_str(), "ca" | "nu" | "hc"));
    if parsed.keyword("ca").is_some() && !keep_ca {
        resolved_locale.remove_keyword("ca");
    }
    if parsed.keyword("nu").is_some() && !keep_nu {
        resolved_locale.remove_keyword("nu");
    }
    let use_default_date = date_style.is_none() && time_style.is_none() && !has_explicit;
    let default_date = use_default_date;
    let has_time_style = time_style.is_some();
    let (weekday, era, year, month, day, hour, minute, second, fractional, time_zone_name) =
        if use_default_date {
            (
                None,
                None,
                Some("numeric".to_owned()),
                Some("numeric".to_owned()),
                Some("numeric".to_owned()),
                None,
                None,
                None,
                0,
                None,
            )
        } else if date_style.is_some() || time_style.is_some() {
            (None, None, None, None, None, None, None, None, 0, None)
        } else {
            (
                weekday,
                era,
                year,
                month,
                day,
                hour,
                minute,
                second,
                fractional,
                time_zone_name,
            )
        };
    let has_hour = hour.is_some() || has_time_style;
    let locale_hour_cycle = match parsed.keyword("hc") {
        Some(value) => Some(value),
        None => {
            let language = parsed.language.as_str();
            let h12 = matches!(language, "en" | "hi" | "ar" | "zh" | "ko");
            Some(if h12 { "h12" } else { "h23" }.to_owned())
        }
    };
    let (hour_cycle, hour12) = if !has_hour {
        (String::new(), false)
    } else if let Some(flag) = hour12_option {
        if flag {
            let cycle = if parsed.language == "ja" {
                "h11"
            } else {
                "h12"
            };
            (cycle.to_owned(), true)
        } else {
            ("h23".to_owned(), false)
        }
    } else if let Some(cycle) = hour_cycle_option.clone().or(locale_hour_cycle.clone()) {
        let is12 = matches!(cycle.as_str(), "h11" | "h12");
        (cycle, is12)
    } else {
        ("h12".to_owned(), true)
    };
    if hour12_option.is_some() {
        resolved_locale.remove_keyword("hc");
    } else if let Some(option) = &hour_cycle_option {
        let keep =
            parsed.keyword("hc").as_deref() == Some(option.as_str()) && option == &hour_cycle;
        if !keep {
            resolved_locale.remove_keyword("hc");
        }
    } else if has_hour
        && let Some(cycle) = parsed.keyword("hc")
        && cycle != hour_cycle
    {
        resolved_locale.remove_keyword("hc");
    }
    let hour12_opt = hour12_option
        .map(|flag| flag.to_string())
        .unwrap_or_default();
    let hour_cycle_opt = hour_cycle_option.clone().unwrap_or_default();
    Ok(Config {
        locale: resolved_locale.to_string(),
        calendar,
        numbering_system,
        time_zone,
        hour_cycle,
        hour12,
        has_hour,
        weekday: weekday.unwrap_or_default(),
        era: era.unwrap_or_default(),
        year: year.unwrap_or_default(),
        month: month.unwrap_or_default(),
        day: day.unwrap_or_default(),
        day_period: day_period.unwrap_or_default(),
        hour: hour.unwrap_or_default(),
        minute: minute.unwrap_or_default(),
        second: second.unwrap_or_default(),
        fractional,
        time_zone_name: time_zone_name.unwrap_or_default(),
        date_style: date_style.unwrap_or_default(),
        time_style: time_style.unwrap_or_default(),
        default_date,
        hour12_opt,
        hour_cycle_opt,
    })
}

fn date_for_format(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    let millis = if value.is_undefined() {
        host.now_ms()
    } else if let Some(id) = value.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Date
    {
        f64::from_bits(vm.heap.header(id).payload)
    } else {
        to_num(vm, value)?
    };
    if !millis.is_finite() {
        return Err(err(ErrorKind::RangeError, "invalid time value"));
    }
    let clipped = date_math::time_clip(millis);
    if !clipped.is_finite() {
        return Err(err(ErrorKind::RangeError, "invalid time value"));
    }
    Ok(clipped)
}

pub(super) fn install(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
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
    temporal::install_temporal_locale_string_overrides(vm);
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }
    #[test]
    fn date_time_format_ranges_and_temporal() {
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric',month:'short',day:'numeric'}).formatRange(new Date('2019-01-03T00:00:00Z'), new Date('2019-01-05T00:00:00Z'))"
            ),
            "Jan 3 – 5, 2019"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'Pacific/Apia'}).format(new Temporal.PlainDate(2021, 8, 4))"
            ),
            "8/4/2021"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeStyle:'long',timeZone:'America/Los_Angeles'}).format(new Temporal.PlainTime(2, 0))"
            ),
            "2:00:00 AM"
        );
        assert_eq!(
            eval(
                "(function(){ try { new Intl.DateTimeFormat().format(new Temporal.ZonedDateTime(0n, 'UTC')); return 'no'; } catch(e) { return e.name; } })()"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                "new Intl.DateTimeFormat('en-US',{timeZone:'UTC'}).format(new Temporal.PlainDateTime(2021, 8, 4, 0, 30, 45))"
            ),
            "8/4/2021, 12:30:45 AM"
        );
    }
}
