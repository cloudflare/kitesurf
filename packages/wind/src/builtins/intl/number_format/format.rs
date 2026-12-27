// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What `Intl.NumberFormat` prepares for its options, and how it formats a number with that.
//! The other formatters write their numbers in the same way.

use core::cell::OnceCell;
use std::rc::Rc;

use super::super::misc::{PluralOptions, Rules};
use super::super::parts::{Digits, Parts, digits_of};
use super::super::{LocaleId, formatter, parsed_locale};
use super::decimal::{Decimal, Limits, Rounded, decimal_to_f64, icu_exponent_error, parse_decimal_text};
use super::{Config, DIGITS};
use crate::builtins::{R, err, to_num, to_text};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

#[optimize(size)]
fn percent_needs_nbsp(locale: &LocaleId) -> bool {
    let region = locale.region.as_deref().unwrap_or("");
    match locale.language.as_str() {
        "de" => !matches!(region, "CH" | "LI"),
        "fr" => region != "CH",
        "es" => matches!(region, "" | "ES" | "IC" | "EA" | "GQ" | "CA"),
        "ca" | "gl" => matches!(region, "" | "ES"),
        "lt" | "cs" | "sk" | "ro" | "ru" | "hr" | "sl" | "mk" | "sv" | "da" | "fi" | "nb"
        | "nn" | "no" => true,
        _ => false,
    }
}

/// How a locale separates digits.
/// Indian groups have two digits, except for the last one.
struct Separators {
    decimal: &'static str,
    group: &'static str,
    indian: bool,
}

impl Separators {
    #[optimize(size)]
    fn of(locale: &LocaleId) -> Self {
        let region = locale.region.as_deref().unwrap_or("");
        let (decimal, group) = match locale.language.as_str() {
            "pt" if region == "PT" => (",", "\u{a0}"),
            "pl" => (",", "\u{a0}"),
            "de" | "fr" | "es" | "it" | "pt" | "nl" | "cs" | "sk" | "hu" | "ro" | "id" | "vi"
            | "tr" | "da" | "fi" | "no" | "nb" | "nn" | "sv" | "is" | "hr" | "sr" | "sl" => {
                (",", ".")
            }
            "ar" | "fa" | "ur" | "ps" => ("\u{66b}", "\u{66c}"),
            _ => (".", ","),
        };
        Self {
            decimal,
            group,
            indian: locale.language == "en" && region == "IN",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Special {
    Nan,
    Inf,
}
#[derive(Debug)]
pub(super) struct ParsedValue {
    negative: bool,
    pub(super) special: Option<Special>,
    dec: Decimal,
    pub(super) approx: f64,
}

impl ParsedValue {
    #[optimize(size)]
    pub(super) fn of(number: f64) -> Self {
        let special = if number.is_nan() {
            Some(Special::Nan)
        } else {
            number.is_infinite().then_some(Special::Inf)
        };
        Self {
            negative: number.is_sign_negative() && !number.is_nan(),
            special,
            dec: match special {
                Some(_) => Decimal::zero(),
                None => Decimal::of(number.abs()),
            },
            approx: number,
        }
    }

    fn of_decimal(negative: bool, dec: Decimal) -> Self {
        Self {
            negative,
            special: None,
            approx: decimal_to_f64(&dec) * if negative { -1.0 } else { 1.0 },
            dec,
        }
    }

    /// Reads text in decimal notation, which can have more digits than a Number keeps.
    /// Everything else, such as hexadecimal numbers, has to be converted to a Number.
    #[optimize(size)]
    pub(super) fn of_text(text: &str) -> R<Option<Self>> {
        let text = text.trim();
        if text == "NaN" {
            return Ok(Some(Self::of(f64::NAN)));
        }
        let (negative, body) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        if body == "Infinity" {
            let infinity = f64::INFINITY;
            return Ok(Some(Self::of(if negative { -infinity } else { infinity })));
        }
        let Some(dec) = parse_decimal_text(body) else {
            return Ok(None);
        };
        if icu_exponent_error(&dec, body) {
            return Err(err(ErrorKind::TypeError, "Internal error. Icu error."));
        }
        if decimal_to_f64(&dec).is_infinite() {
            let infinity = if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
            return Ok(Some(Self::of(infinity)));
        }
        Ok(Some(Self::of_decimal(negative, dec)))
    }
}

#[optimize(size)]
pub(super) fn parse_math_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<ParsedValue> {
    if let Some(id) = value.as_bigint() {
        let text = vm.heap.bigint(id).map(|big| big.to_string());
        let text = text.as_deref().unwrap_or("0");
        let negative = text.starts_with('-');
        let dec = parse_decimal_text(text).unwrap_or_else(Decimal::zero);
        return Ok(ParsedValue::of_decimal(negative, dec));
    }
    if value.is_string() {
        let text = to_text(vm, host, value)?;
        if let Some(parsed) = ParsedValue::of_text(&text)? {
            return Ok(parsed);
        }
    }
    to_num(vm, host, value).map(ParsedValue::of)
}

/// A power of a thousand, or of another number, that compact notation writes as a word.
/// The gap is what separates the word from the number, and can be empty.
struct Scale {
    exponent: i32,
    gap: &'static str,
    word: &'static str,
}

/// A formatter with everything that depends on its options alone. Without this, each number
/// would need a dozen lookups by the text of the locale.
pub(in crate::builtins::intl) struct NumberFormatter {
    pub(super) config: Config,
    pub(super) locale: Rc<LocaleId>,
    digits: Digits,
    separators: Separators,
    percent_space: bool,
    /// The longest integer that is not split into groups.
    /// Without grouping, no integer is longer.
    ungrouped: usize,
    /// The unit of compound names that start with it, as in Japanese.
    /// It comes before the sign.
    lead: Parts,
    before: Parts,
    after: Parts,
    /// The unit for numbers in the plural category "one", and for all other numbers.
    /// Most languages use one short form for both.
    units: [Parts; 2],
    rules: OnceCell<Rules>,
}

impl NumberFormatter {
    pub(super) fn read(state: &str) -> Self {
        Self::new(Config::decode(state))
    }

    #[optimize(size)]
    fn new(config: Config) -> Self {
        let locale = parsed_locale(&config.locale);
        let polish = config.locale.split('-').next() == Some("pl");
        let mut formatter = Self {
            digits: digits_of(DIGITS, &config.numbering_system),
            separators: Separators::of(&locale),
            percent_space: percent_needs_nbsp(&locale),
            ungrouped: match config.use_grouping {
                "false" => usize::MAX,
                "always" => 3,
                "min2" => 4,
                _ if polish => 4,
                _ => 3,
            },
            lead: Parts::default(),
            before: Parts::default(),
            after: Parts::default(),
            units: Default::default(),
            rules: OnceCell::new(),
            config,
            locale,
        };
        match formatter.config.style {
            "currency" => formatter.prepare_currency(),
            "unit" => formatter.prepare_unit(),
            _ => {}
        }
        formatter
    }

    /// A formatter for plain numbers without a sign and with up to three fraction digits.
    /// `Intl.RelativeTimeFormat` writes its sign as a word.
    pub(in crate::builtins::intl) fn unsigned(locale: &str, numbering_system: &str) -> Self {
        Self::new(Config {
            sign_display: "never",
            ..Config::plain(locale, numbering_system)
        })
    }

    fn region(&self) -> &str {
        self.locale.region.as_deref().unwrap_or("")
    }

    pub(in crate::builtins::intl) fn rules(&self) -> &Rules {
        self.rules
            .get_or_init(|| Rules::new(&self.locale.language, self.region(), false))
    }

    #[optimize(size)]
    fn prepare_currency(&mut self) {
        let config = &self.config;
        let (symbol, is_code) = currency_display_text(config, &self.locale.language);
        let western_prefix = matches!(self.locale.language.as_str(), "en" | "zh" | "ja" | "ko");
        if is_code || (western_prefix && symbol != config.currency) {
            self.before.push("currency", symbol);
            if is_code && !symbol.is_empty() {
                self.before.push("literal", " ");
            }
        } else {
            if !western_prefix {
                self.after.push("literal", "\u{a0}");
            }
            self.after.push("currency", symbol);
        }
    }

    #[optimize(size)]
    fn prepare_unit(&mut self) {
        let config = &self.config;
        let long = config.unit_display == "long";
        if config.unit == "kilometer-per-hour"
            && let Some((lead, parts)) = localized_speed(&self.locale, long)
        {
            for unit in &mut self.units {
                for &text in parts {
                    let kind = if text == " " { "literal" } else { "unit" };
                    unit.push(kind, text);
                }
            }
            if !lead.is_empty() {
                self.lead.push("unit", lead);
                self.lead.push("literal", " ");
            }
            return;
        }
        for (unit, one) in self.units.iter_mut().zip([true, false]) {
            let (text, space) = unit_display_text(config, one);
            if space {
                unit.push("literal", " ");
            }
            unit.push("unit", &text);
        }
    }

    fn unit_for(&self, number: f64) -> &Parts {
        let [one, other] = &self.units;
        if one != other && self.plural_category(number) == "one" {
            one
        } else {
            other
        }
    }

    #[optimize(size)]
    fn plural_category(&self, number: f64) -> &'static str {
        let (config, limits) = (&self.config, self.config.limits);
        let compact_auto = config.notation == "compact"
            && limits.min_sig == 0
            && limits.max_sig == 0
            && limits.min_frac == 0
            && limits.max_frac == 3
            && limits.priority == "auto"
            && limits.increment == 1;
        let options = PluralOptions {
            notation: config.notation,
            limits,
            compact_auto,
        };
        options.select(self.rules(), &self.locale, number)
    }

    /// Finds the word for a large number in compact notation. `size` is the number to write, and
    /// `original` the one before it became a percentage.
    #[optimize(size)]
    fn compact_scale(&self, size: f64, original: f64, magnitude: i64) -> Option<Scale> {
        let long = self.config.compact_display == "long";
        let thousands =
            |least: i32| (magnitude.div_euclid(3) * 3).clamp(i64::from(least), 12) as i32;
        let scale = |exponent, gap, word| {
            Some(Scale {
                exponent,
                gap,
                word,
            })
        };
        match self.locale.language.as_str() {
            "de" if long => {
                let exponent = thousands(3);
                let number = original / 10f64.powi(exponent);
                let options = PluralOptions::DEFAULT;
                let one = options.select(self.rules(), &self.locale, number) == "one";
                let word = match exponent {
                    3 => "Tausend",
                    6 if one => "Million",
                    6 => "Millionen",
                    9 if one => "Milliarde",
                    9 => "Milliarden",
                    _ if one => "Billion",
                    _ => "Billionen",
                };
                scale(exponent, " ", word)
            }
            "de" if size >= 1e6 => match thousands(6) {
                6 => scale(6, "\u{a0}", "Mio."),
                9 => scale(9, "\u{a0}", "Mrd."),
                exponent => scale(exponent, "\u{a0}", "Bio."),
            },
            "de" => None,
            "ko" if size >= 1e12 => scale(12, "", "조"),
            "ko" if size >= 1e8 => scale(8, "", "억"),
            "ko" if size >= 1e4 => scale(4, "", "만"),
            "ko" => scale(3, "", "천"),
            "ja" | "zh" if size >= 1e8 => scale(8, "", "億"),
            "ja" | "zh" if size >= 1e4 && self.region() == "TW" => scale(4, "", "萬"),
            "ja" | "zh" if size >= 1e4 => scale(4, "", "万"),
            "ja" | "zh" => None,
            "en" if self.region() == "IN" && size >= 1e5 => scale(5, "", "L"),
            _ => {
                let exponent = thousands(3);
                let (short, word) = match exponent {
                    3 => ("K", "thousand"),
                    6 => ("M", "million"),
                    9 => ("B", "billion"),
                    _ => ("T", "trillion"),
                };
                if long {
                    scale(exponent, " ", word)
                } else {
                    scale(exponent, "", short)
                }
            }
        }
    }

    fn exponent_of(&self, number: &Decimal) -> i64 {
        if number.is_zero() {
            return 0;
        }
        match self.config.notation {
            "engineering" => (number.point - 1).div_euclid(3) * 3,
            _ => number.point - 1,
        }
    }

    #[optimize(size)]
    fn sign_of(&self, negative: bool, is_zero: bool) -> Option<&'static str> {
        let (minus, plus) = (Some("minusSign"), Some("plusSign"));
        match self.config.sign_display {
            "never" => None,
            "always" if negative => minus,
            "always" => plus,
            "exceptZero" | "negative" if is_zero => None,
            "exceptZero" if !negative => plus,
            _ if negative => minus,
            _ => None,
        }
    }

    fn push_percent(&self, out: &mut Parts) {
        if self.config.style == "percent" {
            if self.percent_space {
                out.push("literal", "\u{a0}");
            }
            out.push("percentSign", "%");
        }
    }

    #[optimize(size)]
    fn format_special(&self, special: Special, negative: bool) -> Parts {
        let mut out = Parts::default();
        let sign = match (special, self.config.sign_display) {
            (Special::Nan, "always") => Some("plusSign"),
            (Special::Nan, _) => None,
            (Special::Inf, _) => self.sign_of(negative, false),
        };
        push_sign(&mut out, sign);
        match special {
            Special::Nan if self.locale.language == "zh" && self.region() == "TW" => {
                out.push("nan", "非數值");
            }
            Special::Nan => out.push("nan", "NaN"),
            Special::Inf => out.push("infinity", "∞"),
        }
        self.push_percent(&mut out);
        out
    }

    #[optimize(size)]
    pub(super) fn format(&self, value: &ParsedValue) -> Parts {
        if let Some(special) = value.special {
            return self.format_special(special, value.negative);
        }
        let config = &self.config;
        let mut limits = config.limits;
        let mut number = value.dec.clone();
        let mut size = value.approx.abs();
        if config.style == "percent" {
            number.point += 2;
            size *= 100.0;
        }
        let (mut scale, mut exponent) = (None, None);
        match config.notation {
            "compact" => {
                if size >= 1000.0 {
                    scale = self.compact_scale(size, value.approx.abs(), number.point - 1);
                }
                if let Some(scale) = &scale {
                    number.point -= i64::from(scale.exponent);
                }
                limits = limits.with_fraction(compact_max_frac(&number));
            }
            "scientific" | "engineering" => {
                let power = self.exponent_of(&number);
                number.point -= power;
                exponent = Some(power);
                if limits.min_sig == 0 && limits.max_sig == 0 {
                    limits = limits.with_fraction(3);
                }
            }
            _ => {}
        }
        let rounded = Rounded::new(number, &limits, value.negative);
        let sign = self.sign_of(value.negative, rounded.is_zero);
        let accounting = config.currency_sign == "accounting"
            && sign == Some("minusSign")
            && matches!(self.locale.language.as_str(), "en" | "zh" | "ja" | "ko");
        let mut out = Parts::roomy();
        out.append(&self.lead);
        if accounting {
            out.push("literal", "(");
        } else {
            push_sign(&mut out, sign);
        }
        out.append(&self.before);
        self.push_digits(&rounded, &mut out);
        if let Some(exponent) = exponent {
            out.push("exponentSeparator", "E");
            if exponent < 0 {
                out.push("exponentMinusSign", "-");
            }
            let magnitude = exponent.unsigned_abs();
            if let Ok(small) = i32::try_from(magnitude) {
                out.push_number("exponentInteger", i64::from(small), 1, &None);
            } else {
                let text = magnitude.to_string();
                out.push_ascii("exponentInteger", text.as_bytes(), &None);
            }
        }
        out.append(&self.after);
        self.push_percent(&mut out);
        if let Some(scale) = scale {
            if !scale.gap.is_empty() {
                out.push("literal", scale.gap);
            }
            out.push("compact", scale.word);
        }
        if accounting {
            out.push("literal", ")");
        }
        if config.style == "unit" {
            out.append(self.unit_for(value.approx.abs()));
        }
        out
    }

    /// Writes the digits of a number in their groups.
    /// Only the first group can be shorter than the others.
    #[optimize(size)]
    pub(in crate::builtins::intl) fn push_digits(&self, number: &Rounded, out: &mut Parts) {
        let separators = &self.separators;
        let size = if separators.indian { 2 } else { 3 };
        let mut rest = &number.integer[..];
        let grouped = rest.len() > self.ungrouped;
        while grouped && rest.len() > 3 {
            let (group, after) = rest.split_at((rest.len() - 4) % size + 1);
            out.push_ascii("integer", group, &self.digits);
            out.push("group", separators.group);
            rest = after;
        }
        out.push_ascii("integer", rest, &self.digits);
        if !number.fraction.is_empty() {
            out.push("decimal", separators.decimal);
            out.push_ascii("fraction", &number.fraction, &self.digits);
        }
    }
}

fn push_sign(out: &mut Parts, sign: Option<&'static str>) {
    match sign {
        Some("minusSign") => out.push("minusSign", "-"),
        Some(sign) => out.push(sign, "+"),
        None => {}
    }
}

/// Kilometers per hour in the languages that do not use the English form. Returns the text before
/// the number, which can be empty, and the parts after it.
#[optimize(size)]
fn localized_speed(
    locale: &LocaleId,
    long: bool,
) -> Option<(&'static str, &'static [&'static str])> {
    let taiwan = locale.region.as_deref() == Some("TW");
    Some(match (locale.language.as_str(), long) {
        ("de", true) => ("", &[" ", "Kilometer pro Stunde"]),
        ("de" | "ja", false) => ("", &[" ", "km/h"]),
        ("ja", true) => ("時速", &[" ", "キロメートル"]),
        ("zh", true) if taiwan => ("每小時", &[" ", "公里"]),
        ("zh", false) if taiwan => ("", &[" ", "公里/小時"]),
        ("ko", true) => ("시속", &["킬로미터"]),
        ("ko", false) => ("", &["km/h"]),
        _ => return None,
    })
}
fn compact_max_frac(number: &Decimal) -> u32 {
    if number.is_zero() {
        return 0;
    }
    (2 - number.point).clamp(0, 100) as u32
}
/// The text for the currency of a formatter, and whether that is its code.
/// Unknown currencies always use the code.
#[optimize(size)]
fn currency_display_text<'a>(config: &'a Config, language: &str) -> (&'a str, bool) {
    let code = config.currency.as_str();
    let text = match (config.currency_display, code) {
        ("code", _) => return (code, true),
        ("name", "USD") => "US dollars",
        ("name", "EUR") => "euros",
        ("name", "GBP") => "British pounds",
        ("name", "JPY") => "Japanese yen",
        ("name", "CNY") => "Chinese yuan",
        ("name", "INR") => "Indian rupees",
        ("name", "KRW") => "South Korean won",
        ("name", _) => return (code, true),
        (_, "USD") if matches!(language, "ko" | "zh") => "US$",
        (_, "USD") => "$",
        (_, "EUR") => "€",
        (_, "GBP") => "£",
        (_, "JPY") => "¥",
        (_, "CNY") => "CN¥",
        (_, "INR") => "₹",
        (_, "KRW") => "₩",
        (_, "AUD") => "A$",
        (_, "CAD") => "CA$",
        (_, "CHF") => "CHF",
        (_, "XTS") => "XTS",
        _ => return (code, true),
    };
    (text, false)
}

#[optimize(size)]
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
        match config.unit_display {
            "long" => format!("{} per {}", plural(left), right),
            _ => format!("{}/{}", short_compound(left), short_compound(right)),
        }
    } else {
        match config.unit_display {
            "long" => plural(unit),
            _ => short_standalone(unit),
        }
    };
    (text, config.unit_display != "narrow" && unit != "percent")
}

// DurationFormat access to NumberFormat parts.

pub(super) struct UnitFormatSpec<'a> {
    pub(super) locale: &'a str,
    pub(super) numbering_system: &'a str,
    pub(super) unit: Option<&'a str>,
    pub(super) unit_display: &'static str,
    pub(super) min_int: u32,
    pub(super) min_frac: u32,
    pub(super) max_frac: u32,
    pub(super) use_grouping: bool,
    pub(super) rounding_mode: &'static str,
    pub(super) sign_display: &'static str,
}

#[optimize(size)]
pub(super) fn format_parts_for(spec: &UnitFormatSpec<'_>, value: &ParsedValue) -> Parts {
    let config = Config {
        style: if spec.unit.is_some() {
            "unit"
        } else {
            "decimal"
        },
        unit: spec.unit.unwrap_or("").to_owned(),
        unit_display: spec.unit_display,
        use_grouping: if spec.use_grouping { "auto" } else { "false" },
        sign_display: spec.sign_display,
        limits: Limits {
            min_int: spec.min_int,
            min_frac: spec.min_frac,
            max_frac: spec.max_frac,
            mode: spec.rounding_mode,
            ..Limits::DEFAULT
        },
        ..Config::plain(spec.locale, spec.numbering_system)
    };
    formatter::recall_state(&config.encode(), NumberFormatter::read).format(value)
}
