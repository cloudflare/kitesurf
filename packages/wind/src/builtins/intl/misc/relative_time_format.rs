// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.RelativeTimeFormat` formatting, parts, and resolved options.

use super::super::number_format::{UnitFormatSpec, format_parts_for};
use super::super::{
    BRAND_RELATIVE_TIME_FORMAT, DEFAULT_LOCALE, Host, NUMBERING_SYSTEMS, add_method, brand_state,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum,
    get_option_string, install_constructor, join_fields, make_array_owned, new_object,
    object_proto, options_object, receiver_for_call, set_data_prop, sorted_list,
};
use super::{resolved_with_numbering, split_state, supported_locales_of_common, valid_numbering};
use crate::builtins::{R, arg, err, sval, to_num, to_text, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn relative_time_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(
        vm,
        host,
        this,
        relative_time_ctor,
        "RelativeTimeFormat",
        false,
    )?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = get_option_string(vm, host, options, "numberingSystem")?;
    let style = get_option_enum(vm, host, options, "style", &["long", "short", "narrow"])?
        .unwrap_or_else(|| "long".to_owned());
    let numeric = get_option_enum(vm, host, options, "numeric", &["always", "auto"])?
        .unwrap_or_else(|| "always".to_owned());
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu")
        && sorted_list(NUMBERING_SYSTEMS).contains(&nu.as_str())
    {
        numbering_system = nu;
    }
    if let Some(nu) = numbering {
        let lower = nu.to_ascii_lowercase();
        if !valid_numbering(&lower) {
            return Err(err(ErrorKind::RangeError, "invalid numberingSystem"));
        }
        if sorted_list(NUMBERING_SYSTEMS).contains(&lower.as_str()) {
            numbering_system = lower;
        }
    }
    let state = join_fields(&[
        resolved_with_numbering(&parsed, &numbering_system),
        style,
        numeric,
        numbering_system,
    ]);
    finish_instance(vm, receiver, BRAND_RELATIVE_TIME_FORMAT, &state)
}
fn relative_style_unit(unit: &str, plural: bool, style: &str) -> &'static str {
    if style == "short" || style == "narrow" {
        match (unit, plural) {
            ("year", false) => "yr.",
            ("year", true) => "yr.",
            ("quarter", false) => "qtr.",
            ("quarter", true) => "qtrs.",
            ("month", false) => "mo.",
            ("month", true) => "mo.",
            ("week", false) => "wk.",
            ("week", true) => "wk.",
            ("day", false) => "day",
            ("day", true) => "days",
            ("hour", false) => "hr.",
            ("hour", true) => "hr.",
            ("minute", false) => "min.",
            ("minute", true) => "min.",
            ("second", false) => "sec.",
            ("second", true) => "sec.",
            _ => "",
        }
    } else if plural {
        match unit {
            "year" => "years",
            "quarter" => "quarters",
            "month" => "months",
            "week" => "weeks",
            "day" => "days",
            "hour" => "hours",
            "minute" => "minutes",
            "second" => "seconds",
            _ => "",
        }
    } else {
        match unit {
            "year" => "year",
            "quarter" => "quarter",
            "month" => "month",
            "week" => "week",
            "day" => "day",
            "hour" => "hour",
            "minute" => "minute",
            "second" => "second",
            _ => "",
        }
    }
}
fn polish_category(number: f64) -> &'static str {
    if number.fract() != 0.0 {
        return "other";
    }
    let n = number.abs().trunc() as i64;
    let mod10 = n % 10;
    let mod100 = n % 100;
    if n == 1 {
        "one"
    } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
        "few"
    } else {
        "many"
    }
}
fn polish_relative_unit(unit: &str, category: &str, style: &str) -> &'static str {
    if style == "long" {
        match (unit, category) {
            ("second", "one") => "sekundę",
            ("second", "few" | "other") => "sekundy",
            ("second", _) => "sekund",
            ("minute", "one") => "minutę",
            ("minute", "few" | "other") => "minuty",
            ("minute", _) => "minut",
            ("hour", "one") => "godzinę",
            ("hour", "few" | "other") => "godziny",
            ("hour", _) => "godzin",
            ("day", "one") => "dzień",
            ("day", "other") => "dnia",
            ("day", _) => "dni",
            ("week", "one") => "tydzień",
            ("week", "few") => "tygodnie",
            ("week", "other") => "tygodnia",
            ("week", _) => "tygodni",
            ("month", "one") => "miesiąc",
            ("month", "few") => "miesiące",
            ("month", "other") => "miesiąca",
            ("month", _) => "miesięcy",
            ("quarter", "one") => "kwartał",
            ("quarter", "few") => "kwartały",
            ("quarter", "other") => "kwartału",
            ("quarter", _) => "kwartałów",
            ("year", "one") => "rok",
            ("year", "few") => "lata",
            ("year", "other") => "roku",
            ("year", _) => "lat",
            _ => "",
        }
    } else if style == "short" {
        match (unit, category) {
            ("second", _) => "sek.",
            ("minute", _) => "min",
            ("hour", _) => "godz.",
            ("day", "one") => "dzień",
            ("day", "other") => "dnia",
            ("day", _) => "dni",
            ("week", "one") => "tydz.",
            ("week", _) => "tyg.",
            ("month", _) => "mies.",
            ("quarter", _) => "kw.",
            ("year", "one") => "rok",
            ("year", "few") => "lata",
            ("year", "other") => "roku",
            ("year", _) => "lat",
            _ => "",
        }
    } else {
        match (unit, category) {
            ("second", _) => "s",
            ("minute", _) => "min",
            ("hour", _) => "g.",
            ("day", "one") => "dzień",
            ("day", "other") => "dnia",
            ("day", _) => "dni",
            ("week", "one") => "tydz.",
            ("week", _) => "tyg.",
            ("month", _) => "mies.",
            ("quarter", _) => "kw.",
            ("year", "one") => "rok",
            ("year", "few") => "lata",
            ("year", "other") => "roku",
            ("year", _) => "lat",
            _ => "",
        }
    }
}
fn relative_parts(
    vm: &mut Vm,
    host: Host<'_>,
    config: &[String],
    value: Value,
    unit_value: Value,
) -> R<Vec<(String, String, Option<String>)>> {
    let number = to_num(vm, host, value)?;
    if !number.is_finite() {
        return Err(err(
            ErrorKind::RangeError,
            "relative time value must be finite",
        ));
    }
    let raw_unit = to_text(vm, host, unit_value)?;
    let unit = match raw_unit.as_str() {
        "year" | "years" => "year",
        "quarter" | "quarters" => "quarter",
        "month" | "months" => "month",
        "week" | "weeks" => "week",
        "day" | "days" => "day",
        "hour" | "hours" => "hour",
        "minute" | "minutes" => "minute",
        "second" | "seconds" => "second",
        _ => return Err(err(ErrorKind::RangeError, "invalid unit")),
    };
    let numeric = config.get(2).map(String::as_str).unwrap_or("always");
    let style = config.get(1).map(String::as_str).unwrap_or("long");
    let abs = number.abs();
    let plural = abs != 1.0;
    if numeric == "auto" && (abs == 0.0 || abs == 1.0) {
        let phrase = match (unit, abs == 0.0, number.is_sign_negative()) {
            ("year", true, _) => Some("this year"),
            ("year", false, true) => Some("last year"),
            ("year", false, false) => Some("next year"),
            ("quarter", true, _) => Some("this quarter"),
            ("quarter", false, true) => Some("last quarter"),
            ("quarter", false, false) => Some("next quarter"),
            ("month", true, _) => Some("this month"),
            ("month", false, true) => Some("last month"),
            ("month", false, false) => Some("next month"),
            ("week", true, _) => Some("this week"),
            ("week", false, true) => Some("last week"),
            ("week", false, false) => Some("next week"),
            ("day", true, _) => Some("today"),
            ("day", false, true) => Some("yesterday"),
            ("day", false, false) => Some("tomorrow"),
            ("hour", true, _) => Some("this hour"),
            ("minute", true, _) => Some("this minute"),
            ("second", true, _) => Some("now"),
            _ => None,
        };
        if let Some(phrase) = phrase {
            return Ok(vec![("literal".to_owned(), phrase.to_owned(), None)]);
        }
    }
    let locale = config.first().map(String::as_str).unwrap_or("en");
    let numbering = config.get(3).map(String::as_str).unwrap_or("latn");
    let language = locale.split('-').next().unwrap_or("en");
    let spec = UnitFormatSpec {
        locale,
        numbering_system: numbering,
        unit: None,
        unit_display: "short",
        min_int: 1,
        min_frac: 0,
        max_frac: 3,
        use_grouping: true,
        rounding_mode: "halfExpand",
        sign_display: "never",
    };
    let number_parts = format_parts_for(vm, host, &spec, Value::from_number(abs))?;
    let negative = number.is_sign_negative();
    let (prefix_text, suffix_text) = if language == "pl" {
        let category = polish_category(number);
        let unit_text = polish_relative_unit(unit, category, style);
        (
            if negative {
                String::new()
            } else {
                "za ".to_owned()
            },
            if negative {
                format!(" {unit_text} temu")
            } else {
                format!(" {unit_text}")
            },
        )
    } else {
        let unit_text = relative_style_unit(unit, plural, style);
        (
            if negative {
                String::new()
            } else {
                "in ".to_owned()
            },
            if negative {
                format!(" {unit_text} ago")
            } else {
                format!(" {unit_text}")
            },
        )
    };
    let mut parts: Vec<(String, String, Option<String>)> = Vec::new();
    if !prefix_text.is_empty() {
        parts.push(("literal".to_owned(), prefix_text, None));
    }
    for (kind, text) in number_parts {
        parts.push((kind, text, Some(unit.to_owned())));
    }
    parts.push(("literal".to_owned(), suffix_text, None));
    let _ = host;
    Ok(parts)
}
fn relative_format(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_RELATIVE_TIME_FORMAT)?;
    let parts = relative_parts(vm, host, &split_state(&state), arg(args, 0), arg(args, 1))?;
    Ok(sval(
        vm,
        &parts.iter().map(|(_, v, _)| v.as_str()).collect::<String>(),
    ))
}
fn relative_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_RELATIVE_TIME_FORMAT)?;
    let parts = relative_parts(vm, host, &split_state(&state), arg(args, 0), arg(args, 1))?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, unit) in parts {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let kind_value = sval(vm, &kind);
            vm.root_temp(kind_value);
            set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text);
            vm.root_temp(text_value);
            set_data_prop(vm, object, "value", text_value)?;
            if let Some(unit) = unit {
                let unit_value = sval(vm, &unit);
                vm.root_temp(unit_value);
                set_data_prop(vm, object, "unit", unit_value)?;
            }
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn relative_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_RELATIVE_TIME_FORMAT)?;
    let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            let value = sval(vm, text);
            vm.root_temp(value);
            set_data_prop(vm, object, name, value)
        };
        put(
            vm,
            "locale",
            fields.first().map(String::as_str).unwrap_or("en"),
        )?;
        put(
            vm,
            "style",
            fields.get(1).map(String::as_str).unwrap_or("long"),
        )?;
        put(
            vm,
            "numeric",
            fields.get(2).map(String::as_str).unwrap_or("always"),
        )?;
        put(
            vm,
            "numberingSystem",
            fields.get(3).map(String::as_str).unwrap_or("latn"),
        )?;
        Ok(object)
    })
}
pub(in super::super) fn install_relative_time_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "RelativeTimeFormat", relative_time_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "format", relative_format, 2);
    add_method(vm, pv, "formatToParts", relative_format_to_parts, 2);
    add_method(vm, pv, "resolvedOptions", relative_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.RelativeTimeFormat");
}
