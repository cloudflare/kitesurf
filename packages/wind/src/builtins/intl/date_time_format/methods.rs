// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DateTimeFormat` prototype methods, bound formatting, and range formatting.

use super::format::{assemble_parts, local_components};
use super::temporal::{check_temporal_range, format_temporal_value, temporal_kind};
use super::{Config, date_for_format};
use crate::builtins::intl::{
    BRAND_DATE_TIME_FORMAT, BOUND_SLOT, Host, brand_state, canonicalize_locale_list, define_hidden,
    get_option_enum, hidden_value, make_array_owned, make_native, new_object, object_proto,
    options_object, set_data_prop,
};
use crate::builtins::{R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

pub(super) fn format_config_parts(
    vm: &mut Vm,
    host: Host<'_>,
    config: &Config,
    value: Value,
) -> R<Vec<(String, String)>> {
    if let Some(kind) = temporal_kind(vm, value) {
        let (parts, _) = format_temporal_value(vm, config, value, kind)?;
        return Ok(parts);
    }
    let time = date_for_format(vm, host, value)?;
    let parts = local_components(config, time);
    Ok(assemble_parts(config, parts, true))
}
pub(super) fn join_parts(parts: &[(String, String)]) -> String {
    parts.iter().map(|(_, text)| text.as_str()).collect()
}
fn dtf_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    let config = Config::decode(&state);
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
    Ok(sval(vm, &join_parts(&parts)))
}
const LAST_DTF_SLOT: crate::value::SymbolId = crate::value::SymbolId(0x4000_0002);
fn remember_format_target(vm: &mut Vm, value: Value) {
    if let Some(global) = vm.global_object {
        let atom = crate::atom::Atom::from_symbol(LAST_DTF_SLOT);
        let _ = crate::builtins::object::define_data(
            vm,
            global,
            atom,
            value,
            crate::shape::PropertyFlags::WRITABLE,
        );
    }
}
fn last_format_target(vm: &Vm) -> Option<Value> {
    let global = vm.global_object?;
    crate::builtins::object::own_entry(vm, global, crate::atom::Atom::from_symbol(LAST_DTF_SLOT))
        .map(|entry| entry.value)
}
fn format_bound_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let dtf = if brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT).is_ok() {
        this
    } else {
        last_format_target(vm).ok_or_else(|| err(ErrorKind::TypeError, "invalid receiver"))?
    };
    dtf_format_call(vm, host, dtf, args)
}
pub(super) fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    remember_format_target(vm, this);
    if let Some(cached) = hidden_value(vm, id, BOUND_SLOT)
        && cached.as_object().is_some()
    {
        return Ok(cached);
    }
    let bound = make_native(vm, format_bound_call, "", 1);
    define_hidden(vm, id, BOUND_SLOT, bound)?;
    Ok(bound)
}
pub(super) fn format_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    let config = Config::decode(&state);
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
    parts_to_array(vm, parts)
}
fn parts_to_array(vm: &mut Vm, parts: Vec<(String, String)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text) in parts {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let type_value = sval(vm, &kind);
            vm.root_temp(type_value);
            set_data_prop(vm, object, "type", type_value)?;
            let value_value = sval(vm, &text);
            vm.root_temp(value_value);
            set_data_prop(vm, object, "value", value_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn range_sourced_parts(
    config: &Config,
    start_parts: &[(String, String)],
    end_parts: &[(String, String)],
) -> Vec<(String, String, &'static str)> {
    let mut out = Vec::new();
    if start_parts == end_parts {
        for (kind, text) in start_parts {
            out.push((kind.clone(), text.clone(), "shared"));
        }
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
    if month_name_pattern && start_parts.len() == 5 && end_parts.len() == 5 {
        let same_year = start_parts[4].1 == end_parts[4].1;
        let same_month = start_parts[0].1 == end_parts[0].1;
        if same_year {
            let day_start = if same_month { 2 } else { 0 };
            if same_month {
                for (kind, text) in &start_parts[..2] {
                    out.push((kind.clone(), text.clone(), "shared"));
                }
            }
            for (kind, text) in &start_parts[day_start..3] {
                out.push((kind.clone(), text.clone(), "startRange"));
            }
            out.push(("literal".to_owned(), " – ".to_owned(), "shared"));
            for (kind, text) in &end_parts[day_start..3] {
                out.push((kind.clone(), text.clone(), "endRange"));
            }
            for (kind, text) in &start_parts[3..] {
                out.push((kind.clone(), text.clone(), "shared"));
            }
            return out;
        }
    }
    let has_date = start_parts.iter().any(|(kind, _)| {
        matches!(
            kind.as_str(),
            "weekday" | "era" | "year" | "month" | "day" | "relatedYear" | "yearName"
        )
    });
    let has_time = start_parts.iter().any(|(kind, _)| {
        matches!(
            kind.as_str(),
            "dayPeriod" | "hour" | "minute" | "second" | "fractionalSecond" | "timeZoneName"
        )
    });
    let mut prefix = 0;
    let mut suffix = 0;
    if has_date && has_time {
        while prefix < start_parts.len()
            && prefix < end_parts.len()
            && start_parts[prefix] == end_parts[prefix]
        {
            prefix += 1;
        }
        while suffix < start_parts.len() - prefix
            && suffix < end_parts.len() - prefix
            && start_parts[start_parts.len() - 1 - suffix]
                == end_parts[end_parts.len() - 1 - suffix]
        {
            suffix += 1;
        }
    }
    for (kind, text) in &start_parts[..prefix] {
        out.push((kind.clone(), text.clone(), "shared"));
    }
    for (kind, text) in &start_parts[prefix..start_parts.len() - suffix] {
        out.push((kind.clone(), text.clone(), "startRange"));
    }
    out.push(("literal".to_owned(), " – ".to_owned(), "shared"));
    for (kind, text) in &end_parts[prefix..end_parts.len() - suffix] {
        out.push((kind.clone(), text.clone(), "endRange"));
    }
    for (kind, text) in &end_parts[end_parts.len() - suffix..] {
        out.push((kind.clone(), text.clone(), "shared"));
    }
    out
}
pub(super) fn format_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    let config = Config::decode(&state);
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(ErrorKind::TypeError, "formatRange requires two dates"));
    }
    check_temporal_range(vm, host, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
    let sourced = range_sourced_parts(&config, &first, &second);
    Ok(sval(
        vm,
        &sourced
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<String>(),
    ))
}
fn sourced_parts_to_array(vm: &mut Vm, parts: Vec<(String, String, &'static str)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, source) in parts {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let type_value = sval(vm, &kind);
            vm.root_temp(type_value);
            set_data_prop(vm, object, "type", type_value)?;
            let value_value = sval(vm, &text);
            vm.root_temp(value_value);
            set_data_prop(vm, object, "value", value_value)?;
            let source_value = sval(vm, source);
            vm.root_temp(source_value);
            set_data_prop(vm, object, "source", source_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
pub(super) fn format_range_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    let config = Config::decode(&state);
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(
            ErrorKind::TypeError,
            "formatRangeToParts requires two dates",
        ));
    }
    check_temporal_range(vm, host, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
    let sourced = range_sourced_parts(&config, &first, &second);
    sourced_parts_to_array(vm, sourced)
}
pub(super) fn resolved_options(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DATE_TIME_FORMAT)?;
    let config = Config::decode(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            if text.is_empty() {
                return Ok(());
            }
            let value = sval(vm, text);
            vm.root_temp(value);
            set_data_prop(vm, object, name, value)
        };
        put(vm, "locale", &config.locale)?;
        put(vm, "calendar", &config.calendar)?;
        put(vm, "numberingSystem", &config.numbering_system)?;
        put(vm, "timeZone", &config.time_zone)?;
        if config.has_hour {
            put(vm, "hourCycle", &config.hour_cycle)?;
            set_data_prop(
                vm,
                object,
                "hour12",
                if config.hour12 {
                    Value::TRUE
                } else {
                    Value::FALSE
                },
            )?;
        }
        put(vm, "weekday", &config.weekday)?;
        put(vm, "era", &config.era)?;
        put(vm, "year", &config.year)?;
        put(vm, "month", &config.month)?;
        put(vm, "day", &config.day)?;
        put(vm, "dayPeriod", &config.day_period)?;
        put(vm, "hour", &config.hour)?;
        put(vm, "minute", &config.minute)?;
        put(vm, "second", &config.second)?;
        if config.fractional > 0 {
            set_data_prop(
                vm,
                object,
                "fractionalSecondDigits",
                Value::from_i32(config.fractional as i32),
            )?;
        }
        put(vm, "timeZoneName", &config.time_zone_name)?;
        put(vm, "dateStyle", &config.date_style)?;
        put(vm, "timeStyle", &config.time_style)?;
        Ok(object)
    })
}
pub(super) fn supported_locales_of(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let supported: Vec<String> = requested
        .into_iter()
        .filter(|tag| tag.split('-').next() != Some("zxx"))
        .collect();
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(supported.len());
        for tag in supported {
            let value = sval(vm, &tag);
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}
