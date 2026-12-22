// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Temporal object formatting and `toLocaleString` overrides.

use super::format::{
    assemble_parts, calendar_month_name, local_components, localize, month_number_text,
};
#[cfg(feature = "temporal")]
use super::methods::{format_config_parts, join_parts};
#[cfg(feature = "temporal")]
use super::build_config;
use super::{Config, DateParts};
use crate::builtins::date_math;
#[cfg(feature = "temporal")]
use crate::builtins::intl::{Host, get_global_value};
#[cfg(feature = "temporal")]
use crate::builtins::temporal;
use crate::builtins::{R, err, to_num};
#[cfg(feature = "temporal")]
use crate::builtins::{arg, sval, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

#[cfg_attr(not(feature = "temporal"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TemporalKind {
    Instant,
    Zoned,
    Date,
    Time,
    DateTime,
    YearMonth,
    MonthDay,
}
impl TemporalKind {
    fn is_plain(self) -> bool {
        !matches!(self, TemporalKind::Instant | TemporalKind::Zoned)
    }
}
#[cfg(feature = "temporal")]
pub(super) fn temporal_kind(vm: &Vm, value: Value) -> Option<TemporalKind> {
    if temporal::instance_state(vm, value, temporal::TAG_INSTANT).is_some() {
        return Some(TemporalKind::Instant);
    }
    if temporal::instance_state(vm, value, temporal::TAG_ZONED).is_some() {
        return Some(TemporalKind::Zoned);
    }
    if temporal::instance_state(vm, value, temporal::TAG_DATE).is_some() {
        return Some(TemporalKind::Date);
    }
    if temporal::instance_state(vm, value, temporal::TAG_TIME).is_some() {
        return Some(TemporalKind::Time);
    }
    if temporal::instance_state(vm, value, temporal::TAG_DATETIME).is_some() {
        return Some(TemporalKind::DateTime);
    }
    if temporal::instance_state(vm, value, temporal::TAG_YEAR_MONTH).is_some() {
        return Some(TemporalKind::YearMonth);
    }
    if temporal::instance_state(vm, value, temporal::TAG_MONTH_DAY).is_some() {
        return Some(TemporalKind::MonthDay);
    }
    None
}
#[cfg(not(feature = "temporal"))]
pub(super) fn temporal_kind(_vm: &Vm, _value: Value) -> Option<TemporalKind> {
    None
}
#[cfg(feature = "temporal")]
fn parts_from_ymd(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    millis: u16,
) -> DateParts {
    let days = date_math::make_day(
        f64::from(year),
        f64::from(month.saturating_sub(1)),
        f64::from(day),
    ) as i64;
    let display = i64::from(year);
    DateParts {
        weekday: ((days + 4).rem_euclid(7)) as usize,
        year: display,
        month: usize::from(month.saturating_sub(1)),
        day: usize::from(day),
        hour: usize::from(hour),
        minute: usize::from(minute),
        second: usize::from(second),
        millis: usize::from(millis),
        cal_year: display,
        cal_era_year: if display <= 0 { 1 - display } else { display },
        cal_month: usize::from(month),
        cal_day: usize::from(day),
        cal_month_code: usize::from(month),
        cal_leap: false,
    }
}
#[cfg(feature = "temporal")]
fn temporal_parts(vm: &Vm, value: Value, kind: TemporalKind) -> Option<DateParts> {
    match kind {
        TemporalKind::Date => {
            let d = temporal::convert::read_date(vm, value).ok()?;
            Some(parts_from_ymd(d.year(), d.month(), d.day(), 0, 0, 0, 0))
        }
        TemporalKind::Time => {
            let t = temporal::convert::read_time(vm, value).ok()?;
            Some(parts_from_ymd(
                1970,
                1,
                1,
                t.hour(),
                t.minute(),
                t.second(),
                t.millisecond(),
            ))
        }
        TemporalKind::DateTime => {
            let dt = temporal::convert::read_datetime(vm, value).ok()?;
            Some(parts_from_ymd(
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second(),
                dt.millisecond(),
            ))
        }
        TemporalKind::YearMonth => {
            let ym = temporal::convert::read_year_month(vm, value).ok()?;
            Some(parts_from_ymd(ym.year(), ym.month(), 1, 0, 0, 0, 0))
        }
        TemporalKind::MonthDay => {
            let md = temporal::convert::read_month_day(vm, value).ok()?;
            let m = md
                .month_code()
                .as_str()
                .trim_start_matches('M')
                .trim_end_matches('L')
                .parse::<u8>()
                .unwrap_or(1);
            Some(parts_from_ymd(1972, m, md.day(), 0, 0, 0, 0))
        }
        _ => None,
    }
}
#[cfg(not(feature = "temporal"))]
fn temporal_parts(_vm: &Vm, _value: Value, _kind: TemporalKind) -> Option<DateParts> {
    None
}
#[cfg(feature = "temporal")]
fn epoch_milliseconds(vm: &Vm, value: Value) -> f64 {
    let ns = temporal::instance_state(vm, value, temporal::TAG_INSTANT)
        .and_then(|s| s.parse::<i128>().ok())
        .unwrap_or(0);
    ns as f64 / 1_000_000.0
}
#[cfg(not(feature = "temporal"))]
fn epoch_milliseconds(_vm: &Vm, _value: Value) -> f64 {
    f64::NAN
}
fn add_date_defaults(config: &mut Config) {
    config.year = "numeric".to_owned();
    config.month = "numeric".to_owned();
    config.day = "numeric".to_owned();
}
fn add_time_defaults(config: &mut Config) {
    config.hour = "numeric".to_owned();
    config.minute = "numeric".to_owned();
    config.second = "numeric".to_owned();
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
    config.hour12 = matches!(cycle, "h11" | "h12");
    config.hour_cycle = cycle.to_owned();
    config.has_hour = true;
}
fn clear_time_fields(config: &mut Config) {
    config.day_period.clear();
    config.hour.clear();
    config.minute.clear();
    config.second.clear();
    config.fractional = 0;
    config.has_hour = false;
    config.hour12 = false;
    config.hour_cycle.clear();
}
fn prepare_temporal_config(config: &Config, kind: TemporalKind) -> R<Config> {
    let mut c = config.clone();
    let explicit = |c: &Config| {
        !c.weekday.is_empty()
            || !c.year.is_empty()
            || !c.month.is_empty()
            || !c.day.is_empty()
            || !c.day_period.is_empty()
            || !c.hour.is_empty()
            || !c.minute.is_empty()
            || !c.second.is_empty()
            || c.fractional > 0
    };
    let original_explicit = explicit(&c);
    let has_date_style = !c.date_style.is_empty();
    let has_time_style = !c.time_style.is_empty();
    match kind {
        TemporalKind::Instant => {
            if c.default_date {
                add_time_defaults(&mut c);
            }
        }
        TemporalKind::Zoned => {
            if c.default_date {
                add_time_defaults(&mut c);
                c.time_zone_name = "short".to_owned();
            }
        }
        TemporalKind::DateTime => {
            c.time_zone_name.clear();
            if c.default_date {
                add_time_defaults(&mut c);
            }
        }
        TemporalKind::Date => {
            if has_time_style && !has_date_style {
                return Err(err(
                    ErrorKind::TypeError,
                    "no overlap between PlainDate and timeStyle",
                ));
            }
            clear_time_fields(&mut c);
            c.time_style.clear();
            c.time_zone_name.clear();
        }
        TemporalKind::YearMonth => {
            if has_time_style && !has_date_style {
                return Err(err(
                    ErrorKind::TypeError,
                    "no overlap between PlainYearMonth and timeStyle",
                ));
            }
            c.day.clear();
            c.weekday.clear();
            clear_time_fields(&mut c);
            c.time_style.clear();
            c.time_zone_name.clear();
        }
        TemporalKind::MonthDay => {
            if has_time_style && !has_date_style {
                return Err(err(
                    ErrorKind::TypeError,
                    "no overlap between PlainMonthDay and timeStyle",
                ));
            }
            c.year.clear();
            c.era.clear();
            c.weekday.clear();
            clear_time_fields(&mut c);
            c.time_style.clear();
            c.time_zone_name.clear();
        }
        TemporalKind::Time => {
            if has_date_style && !has_time_style {
                return Err(err(
                    ErrorKind::TypeError,
                    "no overlap between PlainTime and dateStyle",
                ));
            }
            c.date_style.clear();
            c.weekday.clear();
            c.era.clear();
            c.year.clear();
            c.month.clear();
            c.day.clear();
            c.time_zone_name.clear();
            if c.default_date {
                add_time_defaults(&mut c);
            }
        }
    }
    let remaining = explicit(&c);
    if original_explicit
        && !remaining
        && c.date_style.is_empty()
        && c.time_style.is_empty()
        && c.time_zone_name.is_empty()
    {
        let has_era = !c.era.is_empty();
        if !(matches!(kind, TemporalKind::Zoned) && has_era) {
            return Err(err(
                ErrorKind::TypeError,
                "no overlap between options and Temporal object",
            ));
        }
    }
    if !remaining && c.date_style.is_empty() && c.time_style.is_empty() {
        match kind {
            TemporalKind::Time => add_time_defaults(&mut c),
            TemporalKind::YearMonth => {
                c.year = "numeric".to_owned();
                c.month = "numeric".to_owned();
            }
            TemporalKind::MonthDay => {
                c.month = "numeric".to_owned();
                c.day = "numeric".to_owned();
            }
            TemporalKind::Date | TemporalKind::DateTime => add_date_defaults(&mut c),
            TemporalKind::Instant => {
                if !c.time_zone_name.is_empty() {
                    add_date_defaults(&mut c);
                    add_time_defaults(&mut c);
                }
            }
            TemporalKind::Zoned => {
                add_date_defaults(&mut c);
                add_time_defaults(&mut c);
                if c.time_zone_name.is_empty() {
                    c.time_zone_name = "short".to_owned();
                }
            }
        }
    }
    if !c.era.is_empty()
        && c.year.is_empty()
        && c.month.is_empty()
        && c.day.is_empty()
        && c.weekday.is_empty()
        && c.hour.is_empty()
        && c.minute.is_empty()
        && c.second.is_empty()
        && c.date_style.is_empty()
        && c.time_style.is_empty()
    {
        match kind {
            TemporalKind::Date | TemporalKind::DateTime => add_date_defaults(&mut c),
            TemporalKind::YearMonth => {
                c.year = "numeric".to_owned();
                c.month = "numeric".to_owned();
            }
            TemporalKind::MonthDay => {
                c.month = "numeric".to_owned();
                c.day = "numeric".to_owned();
            }
            TemporalKind::Time => add_time_defaults(&mut c),
            _ => {}
        }
    }
    Ok(c)
}
fn temporal_date_style_parts(
    config: &Config,
    kind: TemporalKind,
    parts: DateParts,
) -> Vec<(String, String)> {
    let localize_text = |text: &str| localize(text, &config.numbering_system);
    let push = |out: &mut Vec<(String, String)>, kind: &str, text: String| {
        out.push((kind.to_owned(), text));
    };
    let mut out = Vec::new();
    let display_year = parts.cal_era_year;
    let month_long = calendar_month_name(config, &parts, "long");
    let month_short = calendar_month_name(config, &parts, "short");
    match kind {
        TemporalKind::YearMonth => match config.date_style.as_str() {
            "full" | "long" => {
                push(&mut out, "month", month_long);
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "year", localize_text(&display_year.to_string()));
            }
            "medium" => {
                push(&mut out, "month", month_short);
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "year", localize_text(&display_year.to_string()));
            }
            _ => {
                push(
                    &mut out,
                    "month",
                    localize_text(&month_number_text(config, &parts)),
                );
                push(&mut out, "literal", "/".to_owned());
                push(
                    &mut out,
                    "year",
                    localize_text(&format!("{:02}", display_year.rem_euclid(100))),
                );
            }
        },
        TemporalKind::MonthDay => match config.date_style.as_str() {
            "full" | "long" => {
                push(&mut out, "month", month_long);
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            }
            "medium" => {
                push(&mut out, "month", month_short);
                push(&mut out, "literal", " ".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            }
            _ => {
                push(
                    &mut out,
                    "month",
                    localize_text(&month_number_text(config, &parts)),
                );
                push(&mut out, "literal", "/".to_owned());
                push(&mut out, "day", localize_text(&parts.cal_day.to_string()));
            }
        },
        _ => {}
    }
    out
}
#[cfg(feature = "temporal")]
pub(super) fn convert_calendar_parts(calendar: &str, parts: DateParts) -> DateParts {
    if matches!(calendar, "gregory" | "iso8601") {
        return parts;
    }
    let Ok(parsed) = temporal::calendar::parse_calendar(calendar) else {
        return parts;
    };
    let Ok(iso) = temporal_rs::PlainDate::try_new_iso(
        parts.year as i32,
        u8::try_from(parts.month + 1).unwrap_or(1),
        u8::try_from(parts.day).unwrap_or(1),
    ) else {
        return parts;
    };
    let date = iso.with_calendar(parsed);
    let code = date.month_code();
    let digits: String = code
        .as_str()
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .collect();
    let cal_month_code = digits.parse::<usize>().unwrap_or(usize::from(date.month()));
    DateParts {
        cal_year: i64::from(date.year()),
        cal_era_year: i64::from(date.era_year().unwrap_or(date.year())),
        cal_month: usize::from(date.month()),
        cal_day: usize::from(date.day()),
        cal_month_code,
        cal_leap: code.is_leap_month(),
        ..parts
    }
}
#[cfg(not(feature = "temporal"))]
pub(super) fn convert_calendar_parts(_calendar: &str, parts: DateParts) -> DateParts {
    parts
}
pub(super) fn format_temporal_value(
    vm: &mut Vm,
    config: &Config,
    value: Value,
    kind: TemporalKind,
) -> R<(Vec<(String, String)>, f64)> {
    if matches!(kind, TemporalKind::Zoned) {
        return Err(err(
            ErrorKind::TypeError,
            "Temporal.ZonedDateTime is not supported",
        ));
    }
    let prepared = prepare_temporal_config(config, kind)?;
    let (parts, key, include_zone) = if matches!(kind, TemporalKind::Instant | TemporalKind::Zoned)
    {
        let millis = epoch_milliseconds(vm, value);
        let parts = local_components(&prepared, millis);
        (parts, millis, true)
    } else {
        let parts = temporal_parts(vm, value, kind)
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid Temporal object"))?;
        let days =
            date_math::make_day(parts.year as f64, parts.month as f64, parts.day as f64) as i64;
        let key = days as f64 * 86_400_000.0
            + parts.hour as f64 * 3_600_000.0
            + parts.minute as f64 * 60_000.0
            + parts.second as f64 * 1_000.0
            + parts.millis as f64;
        (parts, key, false)
    };
    let out = if !prepared.date_style.is_empty()
        && matches!(kind, TemporalKind::YearMonth | TemporalKind::MonthDay)
    {
        temporal_date_style_parts(&prepared, kind, parts)
    } else {
        assemble_parts(&prepared, parts, include_zone && !kind.is_plain())
    };
    Ok((out, key))
}
pub(super) fn check_temporal_range(
    vm: &mut Vm,
    host: &mut dyn crate::host::HostHooks<Vm>,
    start_value: Value,
    end_value: Value,
) -> R<()> {
    let start_kind = temporal_kind(vm, start_value);
    let end_kind = temporal_kind(vm, end_value);
    if (start_kind.is_some() || end_kind.is_some()) && start_kind != end_kind {
        if start_kind.is_none() {
            let _ = to_num(vm, host, start_value);
        }
        if end_kind.is_none() {
            let _ = to_num(vm, host, end_value);
        }
        return Err(err(ErrorKind::TypeError, "Temporal types must match"));
    }
    #[cfg(feature = "temporal")]
    if let (Some(start_kind), Some(end_kind)) = (start_kind, end_kind) {
        let start = temporal_calendar_identifier(vm, start_value, start_kind);
        let end = temporal_calendar_identifier(vm, end_value, end_kind);
        if let (Some(start), Some(end)) = (start, end)
            && start != end
        {
            return Err(err(ErrorKind::RangeError, "Temporal calendars must match"));
        }
    }
    Ok(())
}
#[cfg(feature = "temporal")]
fn temporal_calendar_identifier(vm: &Vm, value: Value, kind: TemporalKind) -> Option<String> {
    match kind {
        TemporalKind::Date => temporal::convert::read_date(vm, value)
            .ok()
            .map(|date| date.calendar().identifier().to_owned()),
        TemporalKind::DateTime => temporal::convert::read_datetime(vm, value)
            .ok()
            .map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::YearMonth => temporal::convert::read_year_month(vm, value)
            .ok()
            .map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::MonthDay => temporal::convert::read_month_day(vm, value)
            .ok()
            .map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::Zoned => temporal::convert::read_zoned(vm, value)
            .ok()
            .map(|value| value.calendar().identifier().to_owned()),
        TemporalKind::Instant | TemporalKind::Time => None,
    }
}
#[cfg(feature = "temporal")]
fn temporal_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(kind) = temporal_kind(vm, this) else {
        return Err(err(ErrorKind::TypeError, "not a Temporal object"));
    };
    let locales = arg(args, 0);
    let options = arg(args, 1);
    if kind == TemporalKind::Zoned && options.is_object() {
        let atom = vm.atoms.intern("timeZone");
        let value = crate::vm::get_property(vm, host, options, atom)?;
        if !value.is_undefined() {
            return Err(err(
                ErrorKind::TypeError,
                "timeZone is not allowed for ZonedDateTime",
            ));
        }
    }
    let config = build_config(vm, host, locales, options)?;
    if let Some(calendar) = temporal_calendar_identifier(vm, this, kind) {
        let mismatch = match kind {
            TemporalKind::YearMonth | TemporalKind::MonthDay => calendar != config.calendar,
            _ => calendar != "iso8601" && calendar != config.calendar,
        };
        if mismatch {
            return Err(err(ErrorKind::RangeError, "calendar mismatch"));
        }
    }
    let style_conflict = match kind {
        TemporalKind::Date | TemporalKind::YearMonth | TemporalKind::MonthDay => {
            !config.time_style.is_empty()
        }
        TemporalKind::Time => !config.date_style.is_empty(),
        _ => false,
    };
    if style_conflict {
        return Err(err(
            ErrorKind::TypeError,
            "dateStyle/timeStyle do not overlap Temporal object",
        ));
    }
    if kind == TemporalKind::Zoned {
        let zdt = temporal::convert::read_zoned(vm, this)?;
        let mut prepared = prepare_temporal_config(&config, kind)?;
        prepared.time_zone = zdt
            .time_zone()
            .identifier()
            .map_err(temporal::error::temporal_error)?;
        let parts = parts_from_ymd(
            zdt.year(),
            zdt.month(),
            zdt.day(),
            zdt.hour(),
            zdt.minute(),
            zdt.second(),
            zdt.millisecond(),
        );
        let out = assemble_parts(&prepared, parts, true);
        return Ok(sval(vm, &join_parts(&out)));
    }
    let parts = format_config_parts(vm, host, &config, this)?;
    Ok(sval(vm, &join_parts(&parts)))
}
#[cfg(feature = "temporal")]
fn duration_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let _duration = temporal::convert::read_duration(vm, this)?;
    with_roots(vm, |vm| {
        let intl =
            get_global_value(vm, "Intl").ok_or_else(|| err(ErrorKind::Error, "Intl missing"))?;
        let ctor_atom = vm.atoms.intern("DurationFormat");
        let ctor = crate::vm::get_property(vm, host, intl, ctor_atom)?;
        let formatter =
            crate::vm::construct_value_inner(vm, host, ctor, &[arg(args, 0), arg(args, 1)])?;
        vm.root_temp(formatter);
        let format_atom = vm.atoms.intern("format");
        let format = crate::vm::get_property(vm, host, formatter, format_atom)?;
        vm.root_temp(format);
        vm.call_value(format, formatter, &[this], host)
    })
}
#[cfg(feature = "temporal")]
pub(super) fn install_temporal_locale_string_overrides(vm: &mut Vm) {
    for name in [
        "PlainDate",
        "PlainDateTime",
        "PlainTime",
        "PlainYearMonth",
        "PlainMonthDay",
        "Instant",
        "ZonedDateTime",
    ] {
        if let Ok(proto) = temporal::intrinsic_proto(vm, name) {
            temporal::add_method_len(vm, proto, "toLocaleString", temporal_to_locale_string, 0);
        }
    }
    if let Ok(proto) = temporal::intrinsic_proto(vm, "Duration") {
        temporal::add_method_len(vm, proto, "toLocaleString", duration_to_locale_string, 0);
    }
}
