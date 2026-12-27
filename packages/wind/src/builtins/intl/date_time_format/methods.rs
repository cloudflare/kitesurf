// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DateTimeFormat` prototype methods, bound formatting, and range formatting.

use std::rc::Rc;

use super::format::{assemble_parts, local_components};
use super::temporal::{check_temporal_range, format_temporal_value, temporal_kind};
use super::{Config, build_config, date_for_format};
use crate::builtins::intl::formatter::{branded, has_builtin_format, resolved};
use crate::builtins::intl::parts::{Parts, TaggedParts};
use crate::builtins::intl::{
    BRAND_DATE_TIME_FORMAT, Host, ResolvedOptions, alloc_intl_instance, default_proto, get_prop,
    make_bound_function,
};
use crate::builtins::{R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

#[optimize(size)]
pub(super) fn format_config_parts(
    vm: &mut Vm,
    host: Host<'_>,
    config: &Config,
    value: Value,
) -> R<Parts> {
    if let Some(kind) = temporal_kind(vm, value) {
        let (parts, _) = format_temporal_value(vm, config, value, kind)?;
        return Ok(parts);
    }
    let time = date_for_format(vm, host, value)?;
    let parts = local_components(config, time);
    Ok(assemble_parts(config, parts, true))
}
fn config_of(vm: &mut Vm, host: Host<'_>, this: Value) -> R<Rc<Config>> {
    resolved(vm, host, this, BRAND_DATE_TIME_FORMAT, Config::decode)
}
fn dtf_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let config = config_of(vm, host, this)?;
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
    Ok(parts.into_value(vm))
}

/// Formats a date as a new formatter would. It only becomes an object if the page could notice
/// that, because `toLocaleString` runs in loops and the object is garbage at once.
#[optimize(size)]
pub(in crate::builtins::intl) fn to_locale_string(
    vm: &mut Vm,
    host: Host<'_>,
    time: f64,
    locales: Value,
    options: Value,
) -> R<Value> {
    let config = build_config(vm, host, locales, options)?;
    let proto = default_proto(vm, host, "DateTimeFormat")?;
    if has_builtin_format(vm, proto, format_getter) {
        let parts = format_config_parts(vm, host, &config, Value::from_number(time))?;
        return Ok(parts.into_value(vm));
    }
    let formatter = alloc_intl_instance(vm, proto, BRAND_DATE_TIME_FORMAT, &config.encode())?;
    vm.root_temp(formatter);
    let format = get_prop(vm, host, formatter, "format")?;
    vm.root_temp(format);
    vm.call_value(format, formatter, &[Value::from_number(time)], host)
}
pub(super) fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = branded(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    make_bound_function(vm, id, dtf_format_call, 1)
}
#[optimize(size)]
pub(super) fn format_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let config = config_of(vm, host, this)?;
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
    parts.to_array(vm)
}
/// Combines two dates, and tells for each part whether it belongs to one or to both. What both
/// have in common is written once if the format has a pattern for that.
#[optimize(size)]
fn range_sourced_parts(config: &Config, start: &Parts, end: &Parts) -> TaggedParts {
    const SHARED: Option<&str> = Some("shared");
    let mut out = TaggedParts::default();
    if start == end {
        out.copy(start, 0..start.len(), SHARED);
        return out;
    }
    let month_name_pattern = config.date_style.is_empty()
        && config.time_style.is_empty()
        && !config.has_hour
        && config.weekday.is_empty()
        && config.era.is_empty()
        && !config.day.is_empty()
        && !config.year.is_empty()
        && matches!(config.month.as_str(), "short" | "long" | "narrow");
    let same = |index: usize| start.get(index).1 == end.get(index).1;
    let (prefix, suffix) = if month_name_pattern && start.len() == 5 && end.len() == 5 && same(4) {
        (if same(0) { 2 } else { 0 }, 2)
    } else {
        common_ends(start, end)
    };
    out.copy(start, 0..prefix, SHARED);
    out.copy(start, prefix..start.len() - suffix, Some("startRange"));
    out.push("literal", " – ", SHARED);
    out.copy(end, prefix..end.len() - suffix, Some("endRange"));
    out.copy(end, end.len() - suffix..end.len(), SHARED);
    out
}
/// How many parts at the start and at the end of two dates are the same.
/// Formats with only a date or only a time repeat them.
#[optimize(size)]
fn common_ends(start: &Parts, end: &Parts) -> (usize, usize) {
    let has_date = start.iter().any(|(kind, _)| {
        matches!(
            kind,
            "weekday" | "era" | "year" | "month" | "day" | "relatedYear" | "yearName"
        )
    });
    let has_time = start.iter().any(|(kind, _)| {
        matches!(
            kind,
            "dayPeriod" | "hour" | "minute" | "second" | "fractionalSecond" | "timeZoneName"
        )
    });
    if !has_date || !has_time {
        return (0, 0);
    }
    let shorter = start.len().min(end.len());
    let differs = |&index: &usize| start.get(index) != end.get(index);
    let prefix = (0..shorter).find(differs).unwrap_or(shorter);
    let last = |parts: &Parts| parts.len() - 1;
    let differs = |&index: &usize| start.get(last(start) - index) != end.get(last(end) - index);
    let rest = shorter - prefix;
    (prefix, (0..rest).find(differs).unwrap_or(rest))
}
#[optimize(size)]
fn format_both(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    method: &str,
) -> R<TaggedParts> {
    let config = config_of(vm, host, this)?;
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        let message = format!("{method} requires two dates");
        return Err(err(ErrorKind::TypeError, &message));
    }
    check_temporal_range(vm, host, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
    Ok(range_sourced_parts(&config, &first, &second))
}
pub(super) fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = format_both(vm, host, this, args, "formatRange")?;
    Ok(parts.into_value(vm))
}
pub(super) fn format_range_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    format_both(vm, host, this, args, "formatRangeToParts")?.to_array(vm, "source")
}
#[optimize(size)]
pub(super) fn resolved_options(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let config = config_of(vm, host, this)?;
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text_nonempty(vm, "locale", &config.locale)?;
        out.text_nonempty(vm, "calendar", &config.calendar)?;
        out.text_nonempty(vm, "numberingSystem", &config.numbering_system)?;
        out.text_nonempty(vm, "timeZone", &config.time_zone)?;
        if config.has_hour {
            out.text_nonempty(vm, "hourCycle", &config.hour_cycle)?;
            out.boolean(vm, "hour12", config.hour12)?;
        }
        out.text_nonempty(vm, "weekday", &config.weekday)?;
        out.text_nonempty(vm, "era", &config.era)?;
        out.text_nonempty(vm, "year", &config.year)?;
        out.text_nonempty(vm, "month", &config.month)?;
        out.text_nonempty(vm, "day", &config.day)?;
        out.text_nonempty(vm, "dayPeriod", &config.day_period)?;
        out.text_nonempty(vm, "hour", &config.hour)?;
        out.text_nonempty(vm, "minute", &config.minute)?;
        out.text_nonempty(vm, "second", &config.second)?;
        if config.fractional > 0 {
            out.number(vm, "fractionalSecondDigits", config.fractional)?;
        }
        out.text_nonempty(vm, "timeZoneName", &config.time_zone_name)?;
        out.text_nonempty(vm, "dateStyle", &config.date_style)?;
        out.text_nonempty(vm, "timeStyle", &config.time_style)?;
        Ok(out.finish())
    })
}
