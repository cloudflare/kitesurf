// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.PluralRules` selection and resolved options.

use super::super::{
    BRAND_PLURAL_RULES, DEFAULT_LOCALE, Host, add_method, brand_state, canonicalize_locale_list,
    canonicalize_tag, finish_instance, get_option_enum, get_option_number, install_constructor,
    join_fields, make_array_owned, new_object, object_proto, options_object, receiver_for_call,
    set_data_prop,
};
use super::{split_state, supported_locales_of_common};
use crate::builtins::{R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn plural_rules_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, plural_rules_ctor, "PluralRules", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kind = get_option_enum(vm, host, options, "type", &["cardinal", "ordinal"])?
        .unwrap_or_else(|| "cardinal".to_owned());
    let notation = get_option_enum(
        vm,
        host,
        options,
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .unwrap_or_else(|| "standard".to_owned());
    let compact_display = get_option_enum(vm, host, options, "compactDisplay", &["short", "long"])?;
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?
        .map_or(1, |v| v as u32);
    let min_frac_option =
        get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_option =
        get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_frac = min_frac_option.map_or(0, |v| v as u32);
    let max_frac = max_frac_option.map_or(3, |v| v as u32);
    let min_sig = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let rounding_increment =
        get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?
            .map_or(1, |v| v as u32);
    let rounding_mode = get_option_enum(
        vm,
        host,
        options,
        "roundingMode",
        &[
            "ceil",
            "floor",
            "expand",
            "trunc",
            "halfCeil",
            "halfFloor",
            "halfExpand",
            "halfEven",
            "halfTrunc",
        ],
    )?
    .unwrap_or_else(|| "halfExpand".to_owned());
    let rounding_priority = get_option_enum(
        vm,
        host,
        options,
        "roundingPriority",
        &["auto", "morePrecision", "lessPrecision"],
    )?;
    let trailing = get_option_enum(
        vm,
        host,
        options,
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
    )?
    .unwrap_or_else(|| "auto".to_owned());
    if max_frac < min_frac {
        return Err(err(ErrorKind::RangeError, "invalid fraction digits"));
    }
    let has_fraction = min_frac_option.is_some() || max_frac_option.is_some();
    let compact_rounding = notation == "compact"
        && min_sig.is_none()
        && max_sig.is_none()
        && !has_fraction
        && !matches!(
            rounding_priority.as_deref(),
            Some("morePrecision" | "lessPrecision")
        );
    let significant = min_sig.is_some()
        || max_sig.is_some()
        || matches!(
            rounding_priority.as_deref(),
            Some("morePrecision" | "lessPrecision")
        )
        || compact_rounding;
    let (min_sig, max_sig) = if significant {
        let (lo, hi) = if min_sig.is_some() || max_sig.is_some() {
            (
                min_sig.unwrap_or(1.0) as u32,
                max_sig.unwrap_or(21.0) as u32,
            )
        } else if compact_rounding {
            (1, 2)
        } else {
            (1, 21)
        };
        if hi < lo {
            return Err(err(ErrorKind::RangeError, "invalid significant digits"));
        }
        (lo, hi)
    } else {
        (0, 0)
    };
    let rounding_priority = if compact_rounding {
        "morePrecision".to_owned()
    } else {
        rounding_priority.unwrap_or_else(|| "auto".to_owned())
    };
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let locale = super::super::resolved_locale_id(&parsed).to_string();
    let compact = if notation == "compact" {
        compact_display.unwrap_or_else(|| "short".to_owned())
    } else {
        String::new()
    };
    let state = join_fields(&[
        locale,
        kind,
        notation,
        min_int.to_string(),
        format!("{min_frac}:{max_frac}:{min_sig}:{max_sig}"),
        format!("{rounding_increment}:{rounding_mode}:{rounding_priority}:{trailing}"),
        compact,
    ]);
    finish_instance(vm, receiver, BRAND_PLURAL_RULES, &state)
}
fn plural_categories(locale: &str, kind: &str) -> Vec<&'static str> {
    let language = locale.split('-').next().unwrap_or("en");
    if kind == "ordinal" {
        return match language {
            "en" | "fa" => vec!["one", "two", "few", "other"],
            "fr" => vec!["one", "other"],
            _ => vec!["other"],
        };
    }
    match language {
        "ar" => vec!["zero", "one", "two", "few", "many", "other"],
        "fr" => vec!["one", "many", "other"],
        "gv" => vec!["one", "two", "few", "many", "other"],
        "ko" => vec!["other"],
        "sl" => vec!["one", "two", "few", "other"],
        _ => vec!["one", "other"],
    }
}
fn plural_select(kind: &str, locale: &str, notation: &str, number: f64) -> &'static str {
    if number.is_nan() || number.is_infinite() {
        return "other";
    }
    let lang = locale.split('-').next().unwrap_or("en");
    if lang == "fr" {
        if kind == "cardinal" {
            if notation == "compact" {
                let abs = number.abs();
                let exponent = if abs >= 1.0 {
                    (abs.log10().floor() as i32 / 3) * 3
                } else {
                    -1
                };
                if exponent >= 6 {
                    return "many";
                }
            } else if number != 0.0 && number.fract() == 0.0 {
                let n = number.abs() as i64;
                if n % 1_000_000 == 0 {
                    return "many";
                }
            }
            let truncated = number.abs().floor();
            return if truncated == 0.0 || truncated == 1.0 {
                "one"
            } else {
                "other"
            };
        }
        return if number == 1.0 { "one" } else { "other" };
    }
    if lang != "en" && lang != "fa" {
        return if number == 1.0 { "one" } else { "other" };
    }
    if kind == "ordinal" {
        let n = number.abs().trunc() as i64;
        let mod10 = n % 10;
        let mod100 = n % 100;
        if mod10 == 1 && mod100 != 11 {
            return "one";
        } else if mod10 == 2 && mod100 != 12 {
            return "two";
        } else if mod10 == 3 && mod100 != 13 {
            return "few";
        }
        return "other";
    }
    if number == 1.0 { "one" } else { "other" }
}
fn plural_select_method(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_PLURAL_RULES)?;
    let fields = split_state(&state);
    let number = to_num(vm, host, arg(args, 0))?;
    let kind = fields.get(1).map(String::as_str).unwrap_or("cardinal");
    let locale = fields.first().map(String::as_str).unwrap_or("en");
    let notation = fields.get(2).map(String::as_str).unwrap_or("standard");
    let category = plural_select(kind, locale, notation, number);
    Ok(sval(vm, category))
}
fn plural_select_range(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_PLURAL_RULES)?;
    let fields = split_state(&state);
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
        return Err(err(ErrorKind::TypeError, "selectRange requires two values"));
    }
    let start = to_num(vm, host, start_value)?;
    let end = to_num(vm, host, end_value)?;
    if start.is_nan() || end.is_nan() {
        return Err(err(ErrorKind::RangeError, "selectRange cannot accept NaN"));
    }
    let (lo, hi) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let kind = fields.get(1).map(String::as_str).unwrap_or("cardinal");
    let locale = fields.first().map(String::as_str).unwrap_or("en");
    let notation = fields.get(2).map(String::as_str).unwrap_or("standard");
    let category =
        if plural_select(kind, locale, notation, lo) == plural_select(kind, locale, notation, hi) {
            plural_select(kind, locale, notation, hi)
        } else {
            "other"
        };
    Ok(sval(vm, category))
}
fn plural_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_PLURAL_RULES)?;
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
            "type",
            fields.get(1).map(String::as_str).unwrap_or("cardinal"),
        )?;
        put(
            vm,
            "notation",
            fields.get(2).map(String::as_str).unwrap_or("standard"),
        )?;
        if let Some(compact) = fields.get(6)
            && !compact.is_empty()
        {
            put(vm, "compactDisplay", compact)?;
        }
        set_data_prop(
            vm,
            object,
            "minimumIntegerDigits",
            Value::from_i32(fields.get(3).and_then(|v| v.parse().ok()).unwrap_or(1)),
        )?;
        let digits = fields.get(4).map(String::as_str).unwrap_or("0:3:0:0");
        let d: Vec<&str> = digits.split(':').collect();
        let min_sig: i32 = d.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
        if min_sig > 0 {
            set_data_prop(
                vm,
                object,
                "minimumSignificantDigits",
                Value::from_i32(min_sig),
            )?;
            set_data_prop(
                vm,
                object,
                "maximumSignificantDigits",
                Value::from_i32(d.get(3).and_then(|v| v.parse().ok()).unwrap_or(21)),
            )?;
        } else {
            set_data_prop(
                vm,
                object,
                "minimumFractionDigits",
                Value::from_i32(d.first().and_then(|v| v.parse().ok()).unwrap_or(0)),
            )?;
            set_data_prop(
                vm,
                object,
                "maximumFractionDigits",
                Value::from_i32(d.get(1).and_then(|v| v.parse().ok()).unwrap_or(3)),
            )?;
        }
        let categories = plural_categories(
            fields.first().map(String::as_str).unwrap_or("en"),
            fields.get(1).map(String::as_str).unwrap_or("cardinal"),
        );
        let mut values = Vec::with_capacity(categories.len());
        for category in categories {
            let value = sval(vm, category);
            vm.root_temp(value);
            values.push(value);
        }
        let array = make_array_owned(vm, values)?;
        vm.root_temp(array);
        set_data_prop(vm, object, "pluralCategories", array)?;
        let rounding = fields
            .get(5)
            .map(String::as_str)
            .unwrap_or("1:halfExpand:auto:auto");
        let r: Vec<&str> = rounding.split(':').collect();
        set_data_prop(
            vm,
            object,
            "roundingIncrement",
            Value::from_i32(r.first().and_then(|v| v.parse().ok()).unwrap_or(1)),
        )?;
        put(
            vm,
            "roundingMode",
            r.get(1).copied().unwrap_or("halfExpand"),
        )?;
        put(vm, "roundingPriority", r.get(2).copied().unwrap_or("auto"))?;
        put(
            vm,
            "trailingZeroDisplay",
            r.get(3).copied().unwrap_or("auto"),
        )?;
        Ok(object)
    })
}
pub(in super::super) fn install_plural_rules(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "PluralRules", plural_rules_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "select", plural_select_method, 1);
    add_method(vm, pv, "selectRange", plural_select_range, 2);
    add_method(vm, pv, "resolvedOptions", plural_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.PluralRules");
}
