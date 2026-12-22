// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DurationFormat` constructor, formatting, and resolved options.

use super::super::misc::{DURATION_UNITS, duration_fractional_text, duration_values, list_parts};
use super::super::{
    BRAND_DURATION_FORMAT, DEFAULT_LOCALE, Host, add_method, brand_state, canonicalize_locale_list,
    canonicalize_tag, define_proto_constructor, define_to_string_tag, finish_instance,
    get_option_enum, get_option_number, get_option_string, install_constructor, join_fields,
    make_array_owned, new_object, object_proto, options_object_strict, receiver_for_call,
    resolved_locale_id, set_data_prop, split_fields,
};
use super::format::{UnitFormatSpec, format_parts_for};
use super::supported_locales_of;
use super::{is_supported_numbering_system, valid_type_value};
use crate::builtins::{R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn duration_style_values(unit: &str) -> &'static [&'static str] {
    match unit {
        "hours" | "minutes" | "seconds" => &["long", "short", "narrow", "numeric", "2-digit"],
        "milliseconds" | "microseconds" | "nanoseconds" => &["long", "short", "narrow", "numeric"],
        _ => &["long", "short", "narrow"],
    }
}

fn duration_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(
        vm,
        host,
        this,
        duration_format_ctor,
        "DurationFormat",
        false,
    )?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering_option = get_option_string(vm, host, options, "numberingSystem")?;
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu")
        && is_supported_numbering_system(&nu)
    {
        numbering_system = nu;
    }
    if let Some(nu) = numbering_option {
        let lower = nu.to_ascii_lowercase();
        if !valid_type_value(&lower) {
            return Err(err(ErrorKind::RangeError, "invalid numberingSystem"));
        }
        if is_supported_numbering_system(&lower) {
            numbering_system = lower;
        }
    }
    let style = get_option_enum(
        vm,
        host,
        options,
        "style",
        &["long", "short", "narrow", "digital"],
    )?
    .unwrap_or_else(|| "short".to_owned());
    let mut unit_styles: Vec<String> = Vec::new();
    let mut displays: Vec<String> = Vec::new();
    let mut prev_numeric = false;
    let mut hours_auto_explicit = false;
    for unit in DURATION_UNITS {
        let mut allowed: Vec<&str> = duration_style_values(unit).to_vec();
        if style == "digital" && matches!(unit, "hours" | "minutes" | "seconds") {
            allowed.push("numeric");
            allowed.push("2-digit");
        }
        let chosen = get_option_enum(vm, host, options, unit, &allowed)?;
        let display_option = get_option_enum(
            vm,
            host,
            options,
            &format!("{unit}Display"),
            &["auto", "always"],
        )?;
        if unit == "hours" && display_option.as_deref() == Some("auto") {
            hours_auto_explicit = true;
        }
        let display = match &display_option {
            Some(value) => value.clone(),
            None if unit == "minutes" && style == "digital" && hours_auto_explicit => {
                "always".to_owned()
            }
            None => {
                if chosen.is_some() {
                    "always".to_owned()
                } else {
                    "auto".to_owned()
                }
            }
        };
        let mut resolved = match chosen {
            Some(value) => value,
            None => {
                if prev_numeric {
                    if matches!(unit, "minutes" | "seconds") {
                        "2-digit".to_owned()
                    } else if matches!(unit, "milliseconds" | "microseconds" | "nanoseconds") {
                        "numeric".to_owned()
                    } else {
                        "short".to_owned()
                    }
                } else if style == "digital" && matches!(unit, "hours" | "minutes" | "seconds") {
                    if unit == "hours" {
                        "numeric".to_owned()
                    } else {
                        "2-digit".to_owned()
                    }
                } else if style == "digital"
                    && matches!(unit, "milliseconds" | "microseconds" | "nanoseconds")
                {
                    "numeric".to_owned()
                } else if style == "digital" {
                    "short".to_owned()
                } else {
                    style.clone()
                }
            }
        };
        if prev_numeric && matches!(unit, "minutes" | "seconds") && resolved == "numeric" {
            resolved = "2-digit".to_owned();
        }
        if prev_numeric && matches!(resolved.as_str(), "long" | "short" | "narrow") {
            return Err(err(ErrorKind::RangeError, "invalid unit style ordering"));
        }
        prev_numeric = matches!(resolved.as_str(), "numeric" | "2-digit");
        unit_styles.push(resolved);
        displays.push(display);
    }
    let fractional = get_option_number(vm, host, options, "fractionalDigits", 0.0, 9.0)?
        .map(|value| value as u32);
    let mut resolved = resolved_locale_id(&parsed);
    resolved.keywords.retain(|(key, _)| key == "nu");
    if resolved
        .keyword("nu")
        .is_some_and(|nu| !is_supported_numbering_system(&nu) || nu != numbering_system)
    {
        resolved.remove_keyword("nu");
    }
    let mut fields = vec![
        resolved.to_string(),
        numbering_system,
        style,
        fractional.map(|v| v.to_string()).unwrap_or_default(),
    ];
    for index in 0..DURATION_UNITS.len() {
        fields.push(unit_styles[index].clone());
        fields.push(displays[index].clone());
    }
    finish_instance(vm, receiver, BRAND_DURATION_FORMAT, &join_fields(&fields))
}

fn format_parsed_duration(
    vm: &mut Vm,
    host: Host<'_>,
    state: &str,
    input: Value,
) -> R<Vec<(String, String, Option<String>)>> {
    let fields = split_fields(state);
    let values = duration_values(vm, host, input)?;
    let any_negative = values.iter().any(|value| *value < 0.0);
    let locale = fields.first().cloned().unwrap_or_else(|| "en".to_owned());
    let numbering = fields.get(1).cloned().unwrap_or_else(|| "latn".to_owned());
    let style = fields.get(2).cloned().unwrap_or_else(|| "short".to_owned());
    let fractional_digits: Option<u32> = fields
        .get(3)
        .filter(|text| !text.is_empty())
        .and_then(|text| text.parse().ok());
    let unit_styles: Vec<String> = (0..DURATION_UNITS.len())
        .map(|index| {
            fields
                .get(4 + index * 2)
                .cloned()
                .unwrap_or_else(|| "short".to_owned())
        })
        .collect();
    let displays: Vec<String> = (0..DURATION_UNITS.len())
        .map(|index| {
            fields
                .get(5 + index * 2)
                .cloned()
                .unwrap_or_else(|| "auto".to_owned())
        })
        .collect();
    let mut result: Vec<Vec<(String, String, Option<String>)>> = Vec::new();
    let mut need_separator = false;
    let mut display_negative_sign = true;
    for index in 0..DURATION_UNITS.len() {
        let unit = DURATION_UNITS[index];
        let singular = unit.trim_end_matches('s');
        let unit_style = unit_styles[index].as_str();
        let display = displays[index].as_str();
        let mut value = values[index];
        let numeric_style = unit_style == "numeric" || unit_style == "2-digit";
        let next_style = unit_styles.get(index + 1).map(String::as_str);
        let mut combined_text: Option<String> = None;
        let mut combined_zero = false;
        let mut max_frac = 3u32;
        let mut min_frac = 0u32;
        let mut rounding_mode = "halfExpand";
        if matches!(index, 6..=8) && next_style == Some("numeric") {
            let exponent = match index {
                6 => 9,
                7 => 6,
                _ => 3,
            };
            combined_text = Some(duration_fractional_text(&values, exponent));
            combined_zero = match index {
                6 => values[7] == 0.0 && values[8] == 0.0 && values[9] == 0.0 && values[6] == 0.0,
                7 => values[8] == 0.0 && values[9] == 0.0 && values[7] == 0.0,
                _ => values[9] == 0.0 && values[8] == 0.0,
            };
            max_frac = fractional_digits.unwrap_or(9);
            min_frac = fractional_digits.unwrap_or(0);
            rounding_mode = "trunc";
        }
        let display_required = index == 5
            && need_separator
            && (displays.get(6).map(String::as_str) == Some("always")
                || values[6] != 0.0
                || values[7] != 0.0
                || values[8] != 0.0
                || values[9] != 0.0);
        let value_is_zero = if combined_text.is_some() {
            combined_zero
        } else {
            value == 0.0
        };
        if value_is_zero && display == "auto" && !display_required {
            continue;
        }
        let sign_display = if display_negative_sign {
            display_negative_sign = false;
            if value_is_zero && any_negative {
                value = -0.0;
            }
            "auto"
        } else {
            "never"
        };
        let value_arg = match &combined_text {
            Some(text) => sval(vm, text),
            None => Value::from_number(value),
        };
        let spec = UnitFormatSpec {
            locale: &locale,
            numbering_system: &numbering,
            unit: if numeric_style { None } else { Some(singular) },
            unit_display: if numeric_style { "short" } else { unit_style },
            min_int: if unit_style == "2-digit" { 2 } else { 1 },
            min_frac,
            max_frac,
            use_grouping: !numeric_style,
            rounding_mode,
            sign_display,
        };
        let parts = format_parts_for(vm, host, &spec, value_arg)?;
        let with_unit: Vec<(String, String, Option<String>)> = parts
            .into_iter()
            .map(|(kind, text)| (kind, text, Some(singular.to_owned())))
            .collect();
        if !need_separator {
            result.push(with_unit);
            if numeric_style {
                need_separator = true;
            }
        } else {
            let last = result
                .last_mut()
                .ok_or_else(|| err(ErrorKind::InternalError, "duration list missing"))?;
            last.push(("literal".to_owned(), ":".to_owned(), None));
            last.extend(with_unit);
        }
        if combined_text.is_some() {
            break;
        }
    }
    let list_style = if style == "digital" {
        "short"
    } else {
        style.as_str()
    };
    let strings: Vec<String> = result
        .iter()
        .map(|parts| {
            parts
                .iter()
                .map(|(_, text, _)| text.as_str())
                .collect::<String>()
        })
        .collect();
    let rendered = list_parts(&strings, "unit", list_style, &locale);
    let mut source_iter = result.into_iter();
    let mut final_parts = Vec::new();
    for (kind, text) in rendered {
        if kind == "element" {
            if let Some(parts) = source_iter.next() {
                final_parts.extend(parts);
            }
        } else {
            final_parts.push((kind, text, None));
        }
    }
    Ok(final_parts)
}

fn format_duration(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DURATION_FORMAT)?;
    let parts = format_parsed_duration(vm, host, &state, arg(args, 0))?;
    Ok(sval(
        vm,
        &parts
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<String>(),
    ))
}

fn format_duration_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DURATION_FORMAT)?;
    let parts = format_parsed_duration(vm, host, &state, arg(args, 0))?;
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

fn duration_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DURATION_FORMAT)?;
    let fields = split_fields(&state);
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
            "numberingSystem",
            fields.get(1).map(String::as_str).unwrap_or("latn"),
        )?;
        put(
            vm,
            "style",
            fields.get(2).map(String::as_str).unwrap_or("short"),
        )?;
        for (index, unit) in DURATION_UNITS.iter().enumerate() {
            put(
                vm,
                unit,
                fields
                    .get(4 + index * 2)
                    .map(String::as_str)
                    .unwrap_or("short"),
            )?;
            put(
                vm,
                &format!("{unit}Display"),
                fields
                    .get(5 + index * 2)
                    .map(String::as_str)
                    .unwrap_or("auto"),
            )?;
        }
        if let Some(fractional) = fields.get(3)
            && !fractional.is_empty()
        {
            set_data_prop(
                vm,
                object,
                "fractionalDigits",
                Value::from_i32(fractional.parse().unwrap_or(0)),
            )?;
        }
        Ok(object)
    })
}

pub(in crate::builtins::intl) fn install_duration_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "DurationFormat", duration_format_ctor, proto, 0);
    define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "format", format_duration, 1);
    add_method(vm, pv, "formatToParts", format_duration_to_parts, 1);
    add_method(vm, pv, "resolvedOptions", duration_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1);
    define_to_string_tag(vm, proto, "Intl.DurationFormat");
}
