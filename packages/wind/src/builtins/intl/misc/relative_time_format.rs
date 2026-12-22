// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.RelativeTimeFormat` formatting, parts, and resolved options.

use std::rc::Rc;

use super::super::formatter::{self, choice, word};
use super::super::number_format::NumberFormatter;
use super::super::number_format::decimal::{Decimal, Limits, Rounded};
use super::super::parts::TaggedParts;
use super::super::{
    BRAND_RELATIVE_TIME_FORMAT, DEFAULT_LOCALE, Host, NUMBERING_SYSTEMS, add_method,
    canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_string,
    install_constructor, new_object, object_proto, options_object, receiver_for_call,
    set_data_prop, tables,
};
use super::plural_operands::category;
use super::{resolved_with_numbering, supported_locales_of_common, valid_numbering};
use crate::builtins::{R, arg, err, sval, to_num, to_str, with_roots};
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
    let _matcher = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = get_option_string(vm, host, options, "numberingSystem")?;
    let style = choice(vm, host, options, "style", &["long", "short", "narrow"])?;
    let numeric = choice(vm, host, options, "numeric", &["always", "auto"])?;
    let requested = locales.first().map_or(DEFAULT_LOCALE, String::as_str);
    let parsed = canonicalize_tag(requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu")
        && tables::lists(NUMBERING_SYSTEMS, &nu)
    {
        numbering_system = nu;
    }
    if let Some(nu) = numbering {
        let lower = nu.to_ascii_lowercase();
        if !valid_numbering(&lower) {
            return Err(err(ErrorKind::RangeError, "invalid numberingSystem"));
        }
        if tables::lists(NUMBERING_SYSTEMS, &lower) {
            numbering_system = lower;
        }
    }
    let state = [
        resolved_with_numbering(&parsed, &numbering_system).as_str(),
        style.unwrap_or("long"),
        numeric.unwrap_or("always"),
        &numbering_system,
    ]
    .join("\u{1f}");
    finish_instance(vm, receiver, BRAND_RELATIVE_TIME_FORMAT, &state)
}

/// The options, and what it takes to write a number in the locale.
/// Both do not change after the formatter was created.
struct RelativeFormatter {
    locale: String,
    style: &'static str,
    numeric: &'static str,
    numbering_system: String,
    polish: bool,
    numbers: NumberFormatter,
}

impl RelativeFormatter {
    fn read(state: &str) -> Self {
        let mut fields = state.split('\u{1f}');
        let mut next = || fields.next().unwrap_or_default();
        let (locale, style, numeric, numbering_system) = (next(), next(), next(), next());
        Self {
            locale: locale.to_owned(),
            style: word(style),
            numeric: word(numeric),
            numbering_system: numbering_system.to_owned(),
            polish: locale.split('-').next() == Some("pl"),
            numbers: NumberFormatter::unsigned(locale, numbering_system),
        }
    }

    fn of(vm: &mut Vm, host: Host<'_>, this: Value) -> R<Rc<Self>> {
        formatter::resolved(vm, host, this, BRAND_RELATIVE_TIME_FORMAT, Self::read)
    }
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
fn relative_unit(name: &str) -> Option<&'static str> {
    Some(match name {
        "year" | "years" => "year",
        "quarter" | "quarters" => "quarter",
        "month" | "months" => "month",
        "week" | "weeks" => "week",
        "day" | "days" => "day",
        "hour" | "hours" => "hour",
        "minute" | "minutes" => "minute",
        "second" | "seconds" => "second",
        _ => return None,
    })
}
fn relative_phrase(unit: &str, is_zero: bool, negative: bool) -> Option<&'static str> {
    Some(match (unit, is_zero, negative) {
        ("year", true, _) => "this year",
        ("year", false, true) => "last year",
        ("year", false, false) => "next year",
        ("quarter", true, _) => "this quarter",
        ("quarter", false, true) => "last quarter",
        ("quarter", false, false) => "next quarter",
        ("month", true, _) => "this month",
        ("month", false, true) => "last month",
        ("month", false, false) => "next month",
        ("week", true, _) => "this week",
        ("week", false, true) => "last week",
        ("week", false, false) => "next week",
        ("day", true, _) => "today",
        ("day", false, true) => "yesterday",
        ("day", false, false) => "tomorrow",
        ("hour", true, _) => "this hour",
        ("minute", true, _) => "this minute",
        ("second", true, _) => "now",
        _ => return None,
    })
}
fn relative_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<TaggedParts> {
    let formatter = RelativeFormatter::of(vm, host, this)?;
    let number = to_num(vm, host, arg(args, 0))?;
    if !number.is_finite() {
        return Err(err(
            ErrorKind::RangeError,
            "relative time value must be finite",
        ));
    }
    let unit = to_str(vm, host, arg(args, 1))?;
    let unit = vm.heap.strings.with_text(unit, relative_unit);
    let unit = unit.ok_or_else(|| err(ErrorKind::RangeError, "invalid unit"))?;
    Ok(format_relative(&formatter, number, unit))
}
#[inline(never)]
fn format_relative(formatter: &RelativeFormatter, number: f64, unit: &'static str) -> TaggedParts {
    let (size, negative) = (number.abs(), number.is_sign_negative());
    let mut out = TaggedParts::default();
    if formatter.numeric == "auto"
        && (size == 0.0 || size == 1.0)
        && let Some(phrase) = relative_phrase(unit, size == 0.0, negative)
    {
        out.push("literal", phrase, None);
        return out;
    }
    let numbers = &formatter.numbers;
    let rounded = Rounded::new(Decimal::of(size), &Limits::DEFAULT, false);
    let category = category(numbers.rules(), &rounded);
    let (before, name) = if formatter.polish {
        ("za ", polish_relative_unit(unit, category, formatter.style))
    } else {
        (
            "in ",
            relative_style_unit(unit, category != "one", formatter.style),
        )
    };
    if !negative {
        out.push("literal", before, None);
    }
    out.write(Some(unit), |parts| numbers.push_digits(&rounded, parts));
    let after = match (negative, formatter.polish) {
        (false, _) => "",
        (true, true) => " temu",
        (true, false) => " ago",
    };
    out.push("literal", &[" ", name, after].concat(), None);
    out
}
fn relative_format(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = relative_parts(vm, host, this, args)?;
    Ok(parts.into_value(vm))
}
fn relative_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    relative_parts(vm, host, this, args)?.to_array(vm, "unit")
}
fn relative_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let formatter = RelativeFormatter::of(vm, host, this)?;
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm));
        let object = Value::from_object(id);
        vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> {
            let value = sval(vm, text);
            vm.root_temp(value);
            set_data_prop(vm, object, name, value)
        };
        put(vm, "locale", &formatter.locale)?;
        put(vm, "style", formatter.style)?;
        put(vm, "numeric", formatter.numeric)?;
        put(vm, "numberingSystem", &formatter.numbering_system)?;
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
