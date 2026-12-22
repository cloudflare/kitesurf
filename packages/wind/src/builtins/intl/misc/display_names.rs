// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DisplayNames` name resolution and resolved options.

use super::super::{
    BRAND_DISPLAY_NAMES, CALENDARS, CURRENCIES, DEFAULT_LOCALE, Host, add_method, brand_state,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum,
    install_constructor, join_fields, new_object, object_proto, options_object_strict,
    receiver_for_call, set_data_prop, sorted_list,
};
use super::{split_state, supported_locales_of_common, valid_numbering};
use crate::builtins::{R, arg, err, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn display_names_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, display_names_ctor, "DisplayNames", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let style = get_option_enum(vm, host, options, "style", &["narrow", "short", "long"])?
        .unwrap_or_else(|| "long".to_owned());
    let kind = get_option_enum(
        vm,
        host,
        options,
        "type",
        &[
            "language",
            "region",
            "script",
            "currency",
            "calendar",
            "dateTimeField",
        ],
    )?
    .ok_or_else(|| err(ErrorKind::TypeError, "type is required"))?;
    let fallback = get_option_enum(vm, host, options, "fallback", &["code", "none"])?
        .unwrap_or_else(|| "code".to_owned());
    let language_display = get_option_enum(
        vm,
        host,
        options,
        "languageDisplay",
        &["dialect", "standard"],
    )?
    .unwrap_or_else(|| "dialect".to_owned());
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[
        super::super::resolved_locale_id(&parsed).to_string(),
        style,
        kind.clone(),
        fallback,
        if kind == "language" {
            language_display
        } else {
            String::new()
        },
    ]);
    finish_instance(vm, receiver, BRAND_DISPLAY_NAMES, &state)
}
fn display_names_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DISPLAY_NAMES)?;
    let fields = split_state(&state);
    let kind = fields.get(2).map(String::as_str).unwrap_or("language");
    let fallback_none = fields.get(3).map(String::as_str) == Some("none");
    let code = to_text(vm, host, arg(args, 0))?;
    let result = match kind {
        "language" => {
            let canonical = canonicalize_tag(&code)
                .ok_or_else(|| err(ErrorKind::RangeError, "invalid language code"))?;
            if !canonical.attrs.is_empty()
                || !canonical.keywords.is_empty()
                || canonical.transformed.is_some()
                || !canonical.others.is_empty()
                || !canonical.private_use.is_empty()
            {
                return Err(err(ErrorKind::RangeError, "invalid language code"));
            }
            let name = match canonical.to_string().as_str() {
                "en" => Some("English"),
                "de" => Some("German"),
                "fr" => Some("French"),
                "es" => Some("Spanish"),
                "ja" => Some("Japanese"),
                "zh" => Some("Chinese"),
                _ => None,
            };
            match name {
                Some(name) => Some(name.to_owned()),
                None if fallback_none => None,
                None => Some(canonical.to_string()),
            }
        }
        "region" => {
            let valid = (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
                || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
            if !valid {
                return Err(err(ErrorKind::RangeError, "invalid region code"));
            }
            let upper = code.to_ascii_uppercase();
            let name = match upper.as_str() {
                "US" => Some("United States"),
                "GB" => Some("United Kingdom"),
                "DE" => Some("Germany"),
                "FR" => Some("France"),
                "JP" => Some("Japan"),
                "CN" => Some("China"),
                "IN" => Some("India"),
                _ => None,
            };
            match name {
                Some(name) => Some(name.to_owned()),
                None if fallback_none => None,
                None => Some(upper),
            }
        }
        "script" => {
            if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(err(ErrorKind::RangeError, "invalid script code"));
            }
            let title = format!(
                "{}{}",
                code[..1].to_ascii_uppercase(),
                code[1..].to_ascii_lowercase()
            );
            let name = match title.as_str() {
                "Latn" => Some("Latin"),
                "Cyrl" => Some("Cyrillic"),
                "Grek" => Some("Greek"),
                "Arab" => Some("Arabic"),
                "Hans" => Some("Simplified"),
                "Hant" => Some("Traditional"),
                _ => None,
            };
            match name {
                Some(name) => Some(name.to_owned()),
                None if fallback_none => None,
                None => Some(title),
            }
        }
        "currency" => {
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(err(ErrorKind::RangeError, "invalid currency code"));
            }
            let upper = code.to_ascii_uppercase();
            if sorted_list(CURRENCIES).contains(&upper.as_str()) {
                let name = match upper.as_str() {
                    "USD" => "US dollars",
                    "EUR" => "euros",
                    "GBP" => "British pounds",
                    "JPY" => "Japanese yen",
                    "CNY" => "Chinese yuan",
                    "INR" => "Indian rupees",
                    "KRW" => "South Korean won",
                    _ => return Ok(sval(vm, &upper)),
                };
                Some(name.to_owned())
            } else if fallback_none {
                None
            } else {
                Some(upper)
            }
        }
        "calendar" => {
            if !valid_numbering(&code) {
                return Err(err(ErrorKind::RangeError, "invalid calendar code"));
            }
            let lower = code.to_ascii_lowercase();
            if sorted_list(CALENDARS).contains(&lower.as_str()) || !fallback_none {
                Some(lower)
            } else {
                None
            }
        }
        _ => {
            let valid = [
                "era",
                "year",
                "quarter",
                "month",
                "weekOfYear",
                "weekday",
                "day",
                "dayPeriod",
                "hour",
                "minute",
                "second",
                "timeZoneName",
            ];
            if !valid.contains(&code.as_str()) {
                return Err(err(ErrorKind::RangeError, "invalid dateTimeField code"));
            }
            Some(code)
        }
    };
    Ok(result.map_or(Value::UNDEFINED, |text| sval(vm, &text)))
}
fn display_names_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_DISPLAY_NAMES)?;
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
            "type",
            fields.get(2).map(String::as_str).unwrap_or("language"),
        )?;
        put(
            vm,
            "fallback",
            fields.get(3).map(String::as_str).unwrap_or("code"),
        )?;
        if let Some(display) = fields.get(4)
            && !display.is_empty()
        {
            put(vm, "languageDisplay", display)?;
        }
        Ok(object)
    })
}
pub(in super::super) fn install_display_names(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "DisplayNames", display_names_ctor, proto, 2);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "of", display_names_of, 1);
    add_method(vm, pv, "resolvedOptions", display_names_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.DisplayNames");
}
