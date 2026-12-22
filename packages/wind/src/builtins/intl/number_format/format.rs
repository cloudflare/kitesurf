// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.NumberFormat` value parsing and part formatting.

use super::canonicalize_tag;
use super::decimal::{Decimal, decimal_to_f64, format_number_parts, parse_decimal_text, zero_decimal};
use super::{Config, digit_map, localize_digits};
use crate::builtins::number_ops::number_to_string;
use crate::builtins::{R, to_num, to_text};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

fn percent_needs_nbsp(locale: &str) -> bool {
    let Some(parsed) = canonicalize_tag(locale) else {
        return false;
    };
    let region = parsed.region.as_deref().unwrap_or("");
    match parsed.language.as_str() {
        "de" => !matches!(region, "CH" | "LI"),
        "fr" => region != "CH",
        "es" => matches!(region, "" | "ES" | "IC" | "EA" | "GQ" | "CA"),
        "ca" | "gl" => matches!(region, "" | "ES"),
        "lt" | "cs" | "sk" | "ro" | "ru" | "hr" | "sl" | "mk" | "sv" | "da" | "fi" | "nb"
        | "nn" | "no" => true,
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub(super) enum Special {
    Nan,
    Inf,
}
#[derive(Clone, Debug)]
pub(super) struct ParsedValue {
    negative: bool,
    pub(super) special: Option<Special>,
    dec: Decimal,
    pub(super) approx: f64,
}

pub(super) fn parse_math_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<ParsedValue> {
    if let Some(id) = value.as_bigint() {
        let text = vm
            .heap
            .bigint(id)
            .map(|big| big.to_string())
            .unwrap_or_else(|| "0".to_owned());
        let negative = text.starts_with('-');
        let body = text.strip_prefix('-').unwrap_or(&text);
        let dec = parse_decimal_text(body).unwrap_or_else(zero_decimal);
        let approx = decimal_to_f64(&dec) * if negative { -1.0 } else { 1.0 };
        return Ok(ParsedValue {
            negative,
            special: None,
            dec,
            approx,
        });
    }
    if value.is_string() {
        let text = to_text(vm, host, value)?;
        let trimmed = text.trim();
        if trimmed == "NaN" {
            return Ok(ParsedValue {
                negative: false,
                special: Some(Special::Nan),
                dec: zero_decimal(),
                approx: f64::NAN,
            });
        }
        let (negative, body) = if let Some(rest) = trimmed.strip_prefix('-') {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            (false, rest)
        } else {
            (false, trimmed)
        };
        if body == "Infinity" {
            let approx = if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
            return Ok(ParsedValue {
                negative,
                special: Some(Special::Inf),
                dec: zero_decimal(),
                approx,
            });
        }
        if let Some(dec) = parse_decimal_text(body) {
            let approx = decimal_to_f64(&dec) * if negative { -1.0 } else { 1.0 };
            return Ok(ParsedValue {
                negative,
                special: None,
                dec,
                approx,
            });
        }
    }
    let number = to_num(vm, host, value)?;
    let negative = number.is_sign_negative() && !number.is_nan();
    let special = if number.is_nan() {
        Some(Special::Nan)
    } else if number.is_infinite() {
        Some(Special::Inf)
    } else {
        None
    };
    let dec = if special.is_some() {
        zero_decimal()
    } else {
        parse_decimal_text(&number_to_string(number.abs(), 10)).unwrap_or_else(zero_decimal)
    };
    Ok(ParsedValue {
        negative,
        special,
        dec,
        approx: number,
    })
}

pub(super) fn format_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    config: &Config,
    value: Value,
) -> R<(Vec<(String, String)>, f64)> {
    let parsed = parse_math_value(vm, host, value)?;
    Ok((format_parsed_parts(config, &parsed), parsed.approx))
}

pub(super) fn format_parsed_parts(config: &Config, parsed: &ParsedValue) -> Vec<(String, String)> {
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut before_sign: Vec<(String, String)> = Vec::new();
    let is_nan = matches!(parsed.special, Some(Special::Nan));
    let is_inf = matches!(parsed.special, Some(Special::Inf));
    if is_nan || is_inf {
        let sign_kind = if is_nan {
            if config.sign_display == "always" {
                Some("plusSign")
            } else {
                None
            }
        } else if config.sign_display == "never" {
            None
        } else if parsed.negative {
            Some("minusSign")
        } else if matches!(config.sign_display.as_str(), "always" | "exceptZero") {
            Some("plusSign")
        } else {
            None
        };
        if let Some(kind) = sign_kind {
            parts.push((
                kind.to_owned(),
                if kind == "minusSign" { "-" } else { "+" }.to_owned(),
            ));
        }
        let map = digit_map(&config.numbering_system);
        let parsed_locale = canonicalize_tag(&config.locale);
        let traditional_chinese = parsed_locale.as_ref().is_some_and(|locale| {
            locale.language == "zh" && locale.region.as_deref() == Some("TW")
        });
        let (kind, text) = if is_nan {
            (
                "nan",
                if traditional_chinese {
                    "非數值".to_owned()
                } else {
                    "NaN".to_owned()
                },
            )
        } else {
            ("infinity", localize_digits("∞", &map))
        };
        parts.push((kind.to_owned(), text));
        if config.style == "percent" {
            if percent_needs_nbsp(&config.locale) {
                parts.push(("literal".to_owned(), "\u{a0}".to_owned()));
            }
            parts.push(("percentSign".to_owned(), "%".to_owned()));
        }
        return parts;
    }
    let negative = parsed.negative;
    let original_approx = parsed.approx.abs();
    let mut working_dec = parsed.dec.clone();
    let mut working_approx = original_approx;
    let mut prefix: Vec<(String, String)> = Vec::new();
    let mut suffix: Vec<(String, String)> = Vec::new();
    let mut notation_parts: Vec<(String, String)> = Vec::new();
    let mut number_config = config.clone();
    if config.style == "percent" {
        working_dec.point += 2;
        working_approx *= 100.0;
        if percent_needs_nbsp(&config.locale) {
            suffix.push(("literal".to_owned(), "\u{a0}".to_owned()));
        }
        suffix.push(("percentSign".to_owned(), "%".to_owned()));
    }
    if config.notation == "compact" && working_approx >= 1000.0 {
        let parsed_locale = canonicalize_tag(&config.locale);
        let language = parsed_locale
            .as_ref()
            .map(|locale| locale.language.as_str())
            .unwrap_or("en");
        let region = parsed_locale
            .as_ref()
            .and_then(|locale| locale.region.clone())
            .unwrap_or_default();
        let indian = language == "en" && region == "IN";
        let mut scaled = false;
        if language == "de" {
            if config.compact_display == "long" {
                let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(3, 12);
                let scaled_value = original_approx / 10f64.powi(exponent);
                working_approx /= 10f64.powi(exponent);
                working_dec.point -= exponent;
                let category = super::super::misc::plural_operands::select_default(
                    &config.locale,
                    "cardinal",
                    scaled_value,
                );
                let singular = category == "one";
                let long = match exponent {
                    3 => "Tausend",
                    6 if singular => "Million",
                    6 => "Millionen",
                    9 if singular => "Milliarde",
                    9 => "Milliarden",
                    _ if singular => "Billion",
                    _ => "Billionen",
                };
                suffix.push(("literal".to_owned(), " ".to_owned()));
                suffix.push(("compact".to_owned(), long.to_owned()));
                scaled = true;
            } else if working_approx >= 1_000_000.0 {
                let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(6, 12);
                working_approx /= 10f64.powi(exponent);
                working_dec.point -= exponent;
                let short = match exponent {
                    6 => "Mio.",
                    9 => "Mrd.",
                    _ => "Bio.",
                };
                suffix.push(("literal".to_owned(), "\u{a0}".to_owned()));
                suffix.push(("compact".to_owned(), short.to_owned()));
                scaled = true;
            }
        } else if language == "ja" || language == "ko" || language == "zh" {
            let candidate = if language == "ko" {
                if working_approx >= 1e12 {
                    Some((12, "조"))
                } else if working_approx >= 1e8 {
                    Some((8, "억"))
                } else if working_approx >= 1e4 {
                    Some((4, "만"))
                } else {
                    Some((3, "천"))
                }
            } else if working_approx >= 1e8 {
                Some((8, "億"))
            } else if working_approx >= 1e4 {
                Some((4, if region == "TW" { "萬" } else { "万" }))
            } else {
                None
            };
            if let Some((exponent, marker)) = candidate {
                working_approx /= 10f64.powi(exponent);
                working_dec.point -= exponent;
                suffix.push(("compact".to_owned(), marker.to_owned()));
                scaled = true;
            }
        } else if indian && working_approx >= 100_000.0 {
            working_approx /= 100_000.0;
            working_dec.point -= 5;
            suffix.push(("compact".to_owned(), "L".to_owned()));
            scaled = true;
        }
        if !scaled
            && (language == "en"
                || (language != "de" && language != "ja" && language != "ko" && language != "zh"))
        {
            let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(3, 12);
            working_approx /= 10f64.powi(exponent);
            working_dec.point -= exponent;
            let short = match exponent {
                3 => "K",
                6 => "M",
                9 => "B",
                _ => "T",
            };
            let long = match exponent {
                3 => "thousand",
                6 => "million",
                9 => "billion",
                _ => "trillion",
            };
            if config.compact_display == "long" {
                suffix.push(("literal".to_owned(), " ".to_owned()));
                suffix.push(("compact".to_owned(), long.to_owned()));
            } else {
                suffix.push(("compact".to_owned(), short.to_owned()));
            }
        }
        let max_frac = compact_max_frac(working_approx);
        number_config.min_frac = 0;
        number_config.max_frac = max_frac;
        number_config.min_sig = 0;
        number_config.max_sig = 0;
    } else if config.notation == "scientific" || config.notation == "engineering" {
        let exponent = if working_approx == 0.0 {
            0
        } else if config.notation == "engineering" {
            (working_approx.log10() / 3.0).floor() as i32 * 3
        } else {
            working_approx.log10().floor() as i32
        };
        working_approx = if working_approx == 0.0 {
            0.0
        } else {
            working_approx / 10f64.powi(exponent)
        };
        working_dec.point -= exponent;
        if number_config.min_sig == 0 && number_config.max_sig == 0 {
            number_config.min_frac = 0;
            number_config.max_frac = 3;
        }
        notation_parts.push(("exponentSeparator".to_owned(), "E".to_owned()));
        if exponent < 0 {
            notation_parts.push(("exponentMinusSign".to_owned(), "-".to_owned()));
        }
        notation_parts.push(("exponentInteger".to_owned(), exponent.abs().to_string()));
    }
    if config.notation == "compact" && working_approx < 1000.0 {
        let max_frac = compact_max_frac(working_approx);
        number_config.min_frac = 0;
        number_config.max_frac = max_frac;
        number_config.min_sig = 0;
        number_config.max_sig = 0;
    }
    let (number_parts, rounded_zero) = format_number_parts(&number_config, &working_dec, negative);
    let location = canonicalize_tag(&config.locale);
    let language = location
        .as_ref()
        .map(|locale| locale.language.as_str())
        .unwrap_or("en");
    let accounting_locale = matches!(language, "en" | "zh" | "ja" | "ko");
    let sign_kind: Option<&str> = match config.sign_display.as_str() {
        "never" => None,
        "always" => Some(if negative { "minusSign" } else { "plusSign" }),
        "exceptZero" => {
            if rounded_zero {
                None
            } else if negative {
                Some("minusSign")
            } else {
                Some("plusSign")
            }
        }
        "negative" => {
            if negative && !rounded_zero {
                Some("minusSign")
            } else {
                None
            }
        }
        _ => {
            if negative {
                Some("minusSign")
            } else {
                None
            }
        }
    };
    let accounting =
        config.currency_sign == "accounting" && accounting_locale && sign_kind == Some("minusSign");
    if accounting {
        prefix.push(("literal".to_owned(), "(".to_owned()));
        suffix.push(("literal".to_owned(), ")".to_owned()));
    }
    if config.style == "currency" {
        let (symbol, is_code) = currency_display_text(config);
        let western_prefix = matches!(language, "en" | "zh" | "ja" | "ko");
        if is_code || (western_prefix && symbol != config.currency) {
            prefix.push(("currency".to_owned(), symbol.clone()));
            if is_code && !symbol.is_empty() {
                prefix.push(("literal".to_owned(), " ".to_owned()));
            }
        } else {
            suffix.insert(0, ("currency".to_owned(), symbol));
            if !western_prefix {
                suffix.insert(0, ("literal".to_owned(), "\u{a0}".to_owned()));
            }
        }
    }
    if config.style == "unit" {
        if let Some((before, unit_suffix)) = localized_unit(config) {
            before_sign = before;
            suffix.extend(unit_suffix);
        } else {
            let category = plural_category(config, original_approx);
            let (unit_text, space) = unit_display_text(config, category == "one");
            if space {
                suffix.push(("literal".to_owned(), " ".to_owned()));
            }
            suffix.push(("unit".to_owned(), unit_text));
        }
    }
    parts.extend(before_sign);
    if let Some(kind) = sign_kind
        && !accounting
    {
        parts.push((
            kind.to_owned(),
            if kind == "minusSign" { "-" } else { "+" }.to_owned(),
        ));
    }
    parts.extend(prefix);
    parts.extend(number_parts);
    parts.extend(notation_parts);
    parts.extend(suffix);
    parts
}
type UnitParts = (Vec<(String, String)>, Vec<(String, String)>);
fn localized_unit(config: &Config) -> Option<UnitParts> {
    if config.unit != "kilometer-per-hour" {
        return None;
    }
    let parsed = canonicalize_tag(&config.locale);
    let language = parsed
        .as_ref()
        .map(|locale| locale.language.as_str())
        .unwrap_or("en");
    let region = parsed
        .as_ref()
        .and_then(|locale| locale.region.clone())
        .unwrap_or_default();
    let literal = |text: &str| ("literal".to_owned(), text.to_owned());
    let unit = |text: &str| ("unit".to_owned(), text.to_owned());
    match language {
        "de" => Some((
            Vec::new(),
            vec![
                literal(" "),
                unit(if config.unit_display == "long" {
                    "Kilometer pro Stunde"
                } else {
                    "km/h"
                }),
            ],
        )),
        "ja" => {
            if config.unit_display == "long" {
                Some((
                    vec![unit("時速"), literal(" ")],
                    vec![literal(" "), unit("キロメートル")],
                ))
            } else {
                Some((Vec::new(), vec![literal(" "), unit("km/h")]))
            }
        }
        "zh" if region == "TW" => {
            if config.unit_display == "long" {
                Some((
                    vec![unit("每小時"), literal(" ")],
                    vec![literal(" "), unit("公里")],
                ))
            } else {
                Some((Vec::new(), vec![literal(" "), unit("公里/小時")]))
            }
        }
        "ko" => {
            if config.unit_display == "long" {
                Some((vec![unit("시속"), literal(" ")], vec![unit("킬로미터")]))
            } else {
                Some((Vec::new(), vec![unit("km/h")]))
            }
        }
        _ => None,
    }
}
fn compact_max_frac(value: f64) -> u32 {
    if value <= 0.0 {
        return 0;
    }
    (1 - value.log10().floor() as i32).clamp(0, 100) as u32
}
fn currency_display_text(config: &Config) -> (String, bool) {
    if config.currency_display == "code" {
        return (config.currency.clone(), true);
    }
    if config.currency_display == "name" {
        let name = match config.currency.as_str() {
            "USD" => "US dollars",
            "EUR" => "euros",
            "GBP" => "British pounds",
            "JPY" => "Japanese yen",
            "CNY" => "Chinese yuan",
            "INR" => "Indian rupees",
            "KRW" => "South Korean won",
            _ => return (config.currency.clone(), true),
        };
        return (name.to_owned(), false);
    }
    let locale = canonicalize_tag(&config.locale);
    let language = locale
        .as_ref()
        .map(|value| value.language.as_str())
        .unwrap_or("en");
    let symbol = match config.currency.as_str() {
        "USD" if matches!(language, "ko" | "zh") => "US$",
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "CNY" => "CN¥",
        "INR" => "₹",
        "KRW" => "₩",
        "AUD" => "A$",
        "CAD" => "CA$",
        "CHF" => "CHF",
        "XTS" => "XTS",
        _ => return (config.currency.clone(), true),
    };
    (symbol.to_owned(), false)
}
fn plural_category(config: &Config, value: f64) -> &'static str {
    let compact_auto = config.notation == "compact"
        && config.min_sig == 0
        && config.max_sig == 0
        && config.min_frac == 0
        && config.max_frac == 3
        && config.rounding_priority == "auto"
        && config.rounding_increment == 1;
    let options = super::super::misc::plural_operands::OperandOptions {
        notation: &config.notation,
        min_frac: config.min_frac,
        max_frac: config.max_frac,
        min_sig: config.min_sig,
        max_sig: config.max_sig,
        rounding_increment: config.rounding_increment,
        rounding_mode: &config.rounding_mode,
        rounding_priority: &config.rounding_priority,
        trailing_zero: &config.trailing_zero,
        compact_auto,
    };
    super::super::misc::plural_operands::select(&config.locale, "cardinal", value, &options)
}

fn unit_display_text(config: &Config, one: bool) -> (String, bool) {
    let plural = |name: &str| -> String {
        if one {
            return name.to_owned();
        }
        match name {
            "kilometer" => "kilometers",
            "meter" => "meters",
            "hour" => "hours",
            "second" => "seconds",
            "minute" => "minutes",
            "day" => "days",
            "percent" => "percent",
            "year" => "years",
            "month" => "months",
            "week" => "weeks",
            "millisecond" => "milliseconds",
            "microsecond" => "microseconds",
            "nanosecond" => "nanoseconds",
            "gram" => "grams",
            "kilogram" => "kilograms",
            "liter" => "liters",
            "mile" => "miles",
            "foot" => "feet",
            "inch" => "inches",
            "yard" => "yards",
            "pound" => "pounds",
            "ounce" => "ounces",
            other => other,
        }
        .to_owned()
    };
    let short_standalone = |unit: &str| -> String {
        match unit {
            "kilometer" => "km",
            "meter" => "m",
            "hour" => "hr",
            "second" => "sec",
            "minute" => "min",
            "day" => {
                if one {
                    "day"
                } else {
                    "days"
                }
            }
            "week" => "wk",
            "month" => "mo",
            "year" => "yr",
            "percent" => "%",
            "liter" => "L",
            "gram" => "g",
            "kilogram" => "kg",
            "celsius" => "°C",
            "fahrenheit" => "°F",
            "mile" => "mi",
            "foot" => "ft",
            "inch" => "in",
            "yard" => "yd",
            "pound" => "lb",
            "ounce" => "oz",
            other => other,
        }
        .to_owned()
    };
    let short_compound = |unit: &str| -> String {
        match unit {
            "kilometer" => "km",
            "meter" => "m",
            "hour" => "h",
            "second" => "s",
            "minute" => "min",
            "day" => "day",
            "week" => "wk",
            "month" => "mo",
            "year" => "yr",
            "percent" => "%",
            "liter" => "L",
            "gram" => "g",
            "kilogram" => "kg",
            "celsius" => "°C",
            "fahrenheit" => "°F",
            "mile" => "mi",
            "foot" => "ft",
            "inch" => "in",
            "yard" => "yd",
            "pound" => "lb",
            "ounce" => "oz",
            other => other,
        }
        .to_owned()
    };
    let unit = config.unit.as_str();
    let text = if let Some((left, right)) = unit.split_once("-per-") {
        match config.unit_display.as_str() {
            "long" => format!("{} per {}", plural(left), right),
            _ => format!("{}/{}", short_compound(left), short_compound(right)),
        }
    } else {
        match config.unit_display.as_str() {
            "long" => plural(unit),
            _ => short_standalone(unit),
        }
    };
    (text, config.unit_display != "narrow" && unit != "percent")
}

// DurationFormat access to NumberFormat parts.

pub(in crate::builtins::intl) struct UnitFormatSpec<'a> {
    pub locale: &'a str,
    pub numbering_system: &'a str,
    pub unit: Option<&'a str>,
    pub unit_display: &'a str,
    pub min_int: u32,
    pub min_frac: u32,
    pub max_frac: u32,
    pub use_grouping: bool,
    pub rounding_mode: &'a str,
    pub sign_display: &'a str,
}

pub(in crate::builtins::intl) fn format_parts_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    spec: &UnitFormatSpec<'_>,
    value: Value,
) -> R<Vec<(String, String)>> {
    let config = Config {
        locale: spec.locale.to_owned(),
        numbering_system: spec.numbering_system.to_owned(),
        style: if spec.unit.is_some() {
            "unit"
        } else {
            "decimal"
        }
        .to_owned(),
        currency: String::new(),
        currency_display: "symbol".to_owned(),
        currency_sign: "standard".to_owned(),
        unit: spec.unit.unwrap_or("").to_owned(),
        unit_display: spec.unit_display.to_owned(),
        min_int: spec.min_int,
        min_frac: spec.min_frac,
        max_frac: spec.max_frac,
        min_sig: 0,
        max_sig: 0,
        use_grouping: if spec.use_grouping { "auto" } else { "false" }.to_owned(),
        notation: "standard".to_owned(),
        compact_display: "short".to_owned(),
        sign_display: spec.sign_display.to_owned(),
        rounding_increment: 1,
        rounding_mode: spec.rounding_mode.to_owned(),
        rounding_priority: "auto".to_owned(),
        trailing_zero: "auto".to_owned(),
    };
    let (parts, _) = format_parts(vm, host, &config, value)?;
    Ok(parts)
}
