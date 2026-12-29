// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.RelativeTimeFormat` formatting, parts, and resolved options.

use super::super::formatter::{self, choice, locale_matcher, word};
use super::super::{
    BRAND_RELATIVE_TIME_FORMAT, Host, Receiver, ResolvedOptions, add_method,
    canonicalize_locale_list, finish_instance, install_intl_class, numbering_system_name,
    options_object, requested_parts, resolved_locale_with_numbering, type_value_option,
    with_receiver,
};
use crate::builtins::{R, arg, err, to_num, to_str, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn relative_time_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_receiver(
        vm,
        host,
        this,
        relative_time_ctor,
        "RelativeTimeFormat",
        false,
        |vm, host, receiver| relative_time_init(vm, host, receiver, args),
    )
}

fn relative_time_init(vm: &mut Vm, host: Host<'_>, receiver: Receiver, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    locale_matcher(vm, host, options)?;
    let numbering = type_value_option(vm, host, options, "numberingSystem")?;
    let parsed = requested_parts(&locales);
    let (numbering_system, _) = numbering_system_name(parsed.keyword("nu"), numbering);
        resolved_locale_with_numbering(&parsed, &numbering_system).as_str(),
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
        "year" | "years" => "year",
        "quarter" | "quarters" => "quarter",
        "month" | "months" => "month",
        "week" | "weeks" => "week",
        "day" | "days" => "day",
        "hour" | "hours" => "hour",
        "minute" | "minutes" => "minute",
        "second" | "seconds" => "second",
    }
    } else {
        (
        )
    };
    }
}
fn relative_format(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
fn relative_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
fn relative_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text(vm, "locale", &formatter.locale)?;
        out.text(vm, "style", formatter.style)?;
        out.text(vm, "numeric", formatter.numeric)?;
        out.text(vm, "numberingSystem", &formatter.numbering_system)?;
        Ok(out.finish())
    })
}
#[inline(never)]
pub(in super::super) fn install_relative_time_format(vm: &mut Vm, intl: Value) {
    install_intl_class(
        vm,
        intl,
        "RelativeTimeFormat",
        relative_time_ctor,
        0,
        |vm, pv| {
            add_method(vm, pv, "format", relative_format, 2);
            add_method(vm, pv, "formatToParts", relative_format_to_parts, 2);
            add_method(vm, pv, "resolvedOptions", relative_resolved, 0);
        },
    );
}
