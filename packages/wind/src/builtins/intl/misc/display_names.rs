// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.DisplayNames` name resolution and resolved options.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use super::super::formatter::{choice, fields, locale_matcher};
use super::super::{
    BRAND_DISPLAY_NAMES, CALENDARS, CURRENCIES, Field, Host, Receiver, ResolvedOptions, add_method,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum,
    install_intl_class, join_fields, options_object_strict, requested_parts, tables,
    valid_type_value, with_receiver,
};
use crate::builtins::{R, arg, err, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn display_names_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_receiver(
        vm,
        host,
        this,
        display_names_ctor,
        "DisplayNames",
        false,
        |vm, host, receiver| display_names_init(vm, host, receiver, args),
    )
}

fn display_names_init(vm: &mut Vm, host: Host<'_>, receiver: Receiver, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    locale_matcher(vm, host, options)?;
    let style = get_option_enum(vm, host, options, "style", &["narrow", "short", "long"])?
        .unwrap_or_else(|| "long".to_owned());
    let kind = choice(vm, host, options, "type", TYPES)?
        .ok_or_else(|| err(ErrorKind::TypeError, "type is required"))?;
    let fallback = choice(vm, host, options, "fallback", &["code", "none"])?.unwrap_or("code");
    let language_display = choice(
        vm,
        host,
        options,
        "languageDisplay",
        &["dialect", "standard"],
    )?
    .unwrap_or("dialect");
    let parsed = requested_parts(&locales);
    let state = join_fields(&[
        super::super::resolved_locale_id(&parsed)
            .to_string()
            .as_str(),
        style.as_str(),
        kind,
        fallback,
        if kind == "language" {
            language_display
        } else {
            ""
        },
    ]);
    finish_instance(vm, receiver, BRAND_DISPLAY_NAMES, &state)
}
#[rustfmt::skip]
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("en", "English"), ("de", "German"), ("fr", "French"), ("es", "Spanish"), ("ja", "Japanese"),
    ("zh", "Chinese"),
];
#[rustfmt::skip]
const REGION_NAMES: &[(&str, &str)] = &[
    ("US", "United States"), ("GB", "United Kingdom"), ("DE", "Germany"), ("FR", "France"),
    ("JP", "Japan"), ("CN", "China"), ("IN", "India"),
];
#[rustfmt::skip]
const SCRIPT_NAMES: &[(&str, &str)] = &[
    ("Latn", "Latin"), ("Cyrl", "Cyrillic"), ("Grek", "Greek"), ("Arab", "Arabic"),
    ("Hans", "Simplified"), ("Hant", "Traditional"),
];
#[rustfmt::skip]
const CURRENCY_NAMES: &[(&str, &str)] = &[
    ("USD", "US dollars"), ("EUR", "euros"), ("GBP", "British pounds"), ("JPY", "Japanese yen"),
    ("CNY", "Chinese yuan"), ("INR", "Indian rupees"), ("KRW", "South Korean won"),
];
#[rustfmt::skip]
const DATE_TIME_FIELDS: &[&str] = &[
    "era", "year", "quarter", "month", "weekOfYear", "weekday", "day", "dayPeriod", "hour",
    "minute", "second", "timeZoneName",
];

fn name_of(table: &[(&'static str, &'static str)], code: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(key, _)| *key == code)
        .map(|(_, name)| *name)
}
fn display_or_code(name: Option<&'static str>, fallback_none: bool, code: &str) -> Option<String> {
    match name {
        Some(name) => Some(name.to_owned()),
        None if fallback_none => None,
        None => Some(code.to_owned()),
    }
}
fn display_names_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let fields = fields(vm, host, this, BRAND_DISPLAY_NAMES)?;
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
            let name = name_of(LANGUAGE_NAMES, canonical.to_string().as_str());
            display_or_code(name, fallback_none, &canonical.to_string())
        }
        "region" => {
            let valid = (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()))
                || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
            if !valid {
                return Err(err(ErrorKind::RangeError, "invalid region code"));
            }
            let upper = code.to_ascii_uppercase();
            let name = name_of(REGION_NAMES, &upper);
            display_or_code(name, fallback_none, &upper)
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
            let name = name_of(SCRIPT_NAMES, &title);
            display_or_code(name, fallback_none, &title)
        }
        "currency" => {
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(err(ErrorKind::RangeError, "invalid currency code"));
            }
            let upper = code.to_ascii_uppercase();
            if tables::lists(CURRENCIES, &upper) {
                let Some(name) = name_of(CURRENCY_NAMES, &upper) else {
                    return Ok(sval(vm, &upper));
                };
                Some(name.to_owned())
            } else if fallback_none {
                None
            } else {
                Some(upper)
            }
        }
        "calendar" => {
            if !valid_type_value(&code) {
                return Err(err(ErrorKind::RangeError, "invalid calendar code"));
            }
            let lower = code.to_ascii_lowercase();
            if tables::lists(CALENDARS, &lower) || !fallback_none {
                Some(lower)
            } else {
                None
            }
        }
        _ => {
            if !DATE_TIME_FIELDS.contains(&code.as_str()) {
                return Err(err(ErrorKind::RangeError, "invalid dateTimeField code"));
            }
            Some(code)
        }
    };
    Ok(result.map_or(Value::UNDEFINED, |text| sval(vm, &text)))
}
#[rustfmt::skip]
const RESOLVED_FIELDS: &[Field] = &[
    Field::Text("locale", 0, "en"), Field::Text("style", 1, "long"),
    Field::Text("type", 2, "language"), Field::Text("fallback", 3, "code"),
];
#[rustfmt::skip]
const TYPES: &[&str] = &[
    "language", "region", "script", "currency", "calendar", "dateTimeField",
];
fn display_names_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let fields = fields(vm, host, this, BRAND_DISPLAY_NAMES)?;
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.fields(vm, &fields, RESOLVED_FIELDS)?;
        if let Some(display) = fields.get(4)
            && !display.is_empty()
        {
            out.text(vm, "languageDisplay", display)?;
        }
        Ok(out.finish())
    })
}
#[inline(never)]
pub(in super::super) fn install_display_names(vm: &mut Vm, intl: Value) {
    install_intl_class(vm, intl, "DisplayNames", display_names_ctor, 2, |vm, pv| {
        add_method(vm, pv, "of", display_names_of, 1);
        add_method(vm, pv, "resolvedOptions", display_names_resolved, 0);
    });
}
