// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.NumberFormat`, `format`, `formatToParts`, and `formatRange`.

use super::{BRAND_DURATION_FORMAT, BRAND_NUMBER_FORMAT, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, brand_state, canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_enum, get_option_number, get_option_string, install_constructor, join_fields, make_array_owned, make_bound_function, new_object, object_proto, option_get, options_object, options_object_strict, receiver_for_call, sorted_list, split_fields, to_bool, to_text};
use super::misc::{DURATION_UNITS, duration_fractional_text, duration_values, list_parts};
use crate::builtins::number_ops::number_to_string;
use crate::builtins::{FALSE, R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

const DIGITS: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 ahom=𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ bali=᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ tamldec=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩";

pub(super) fn digit_map(system: &str) -> Vec<char> {
    let prefix = format!("{system}=");
    for entry in DIGITS.split_ascii_whitespace() {
        if let Some(rest) = entry.strip_prefix(&prefix) && rest.chars().count() == 10 { return rest.chars().collect() }
    }
    "0123456789".chars().collect()
}

pub(super) fn localize_digits(text: &str, map: &[char]) -> String {
    text.chars().map(|ch| if ch.is_ascii_digit() { map[(ch as u8 - b'0') as usize] } else { ch }).collect()
}

#[derive(Clone, Debug)]
struct Config { locale: String, numbering_system: String, style: String, currency: String, currency_display: String, currency_sign: String, unit: String, unit_display: String, min_int: u32, min_frac: u32, max_frac: u32, min_sig: u32, max_sig: u32, use_grouping: String, notation: String, compact_display: String, sign_display: String, rounding_increment: u32, rounding_mode: String, rounding_priority: String, trailing_zero: String }

impl Config {
    fn encode(&self) -> String {
        join_fields(&[self.locale.clone(), self.numbering_system.clone(), self.style.clone(), self.currency.clone(), self.currency_display.clone(), self.currency_sign.clone(), self.unit.clone(), self.unit_display.clone(), self.min_int.to_string(), self.min_frac.to_string(), self.max_frac.to_string(), format!("{}:{}", self.min_sig, self.max_sig), self.use_grouping.clone(), self.notation.clone(), self.compact_display.clone(), self.sign_display.clone(), format!("{}:{}:{}:{}", self.rounding_increment, self.rounding_mode, self.rounding_priority, self.trailing_zero)])
    }
    fn decode(text: &str) -> Self {
        let fields = split_fields(text); let get = |index: usize| fields.get(index).cloned().unwrap_or_default();
        let sig = get(11); let sig: Vec<&str> = sig.split(':').collect();
        let rounding = get(16); let r: Vec<&str> = rounding.split(':').collect(); let num = |v: &str| v.parse::<u32>().unwrap_or(0);
        Config { locale: get(0), numbering_system: get(1), style: get(2), currency: get(3), currency_display: get(4), currency_sign: get(5), unit: get(6), unit_display: get(7), min_int: num(&get(8)), min_frac: num(&get(9)), max_frac: num(&get(10)), min_sig: num(sig.first().copied().unwrap_or("0")), max_sig: num(sig.get(1).copied().unwrap_or("0")), use_grouping: get(12), notation: get(13), compact_display: get(14), sign_display: get(15), rounding_increment: num(r.first().copied().unwrap_or("1")), rounding_mode: r.get(1).copied().unwrap_or("halfExpand").to_owned(), rounding_priority: r.get(2).copied().unwrap_or("auto").to_owned(), trailing_zero: r.get(3).copied().unwrap_or("auto").to_owned() }
    }
}

fn is_supported_numbering_system(value: &str) -> bool { sorted_list(super::NUMBERING_SYSTEMS).contains(&value) }
fn valid_type_value(value: &str) -> bool { !value.is_empty() && value.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())) }
fn well_formed_currency(value: &str) -> bool { value.len() == 3 && value.bytes().all(|b| b.is_ascii_alphabetic()) }
fn well_formed_unit(value: &str) -> bool {
    let units = sorted_list(super::UNITS);
    if let Some((left, right)) = value.split_once("-per-") { return !right.contains("-per-") && units.contains(&left) && units.contains(&right) }
    units.contains(&value)
}
fn currency_digits(code: &str) -> u32 {
    match code {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3, "CLF" | "UYW" => 4, _ => 2,
    }
}

fn number_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, number_format_ctor, "NumberFormat", true)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering_option = get_option_string(vm, host, options, "numberingSystem")?;
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let extension_nu = parsed.keyword("nu");
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = &extension_nu && is_supported_numbering_system(nu) { numbering_system = nu.clone(); }
    if let Some(nu) = numbering_option {
        let lower = nu.to_ascii_lowercase();
        if !valid_type_value(&lower) { return Err(err(ErrorKind::RangeError, "invalid numberingSystem")) }
        if is_supported_numbering_system(&lower) { numbering_system = lower; }
    }
    let style = get_option_enum(vm, host, options, "style", &["decimal", "percent", "currency", "unit"])?.unwrap_or_else(|| "decimal".to_owned());
    let currency_option = get_option_string(vm, host, options, "currency")?;
    let currency = match currency_option {
        Some(code) => { if !well_formed_currency(&code) { return Err(err(ErrorKind::RangeError, "invalid currency code")) } code.to_ascii_uppercase() }
        None => String::new(),
    };
    let currency_display = get_option_enum(vm, host, options, "currencyDisplay", &["code", "symbol", "narrowSymbol", "name"])?.unwrap_or_else(|| "symbol".to_owned());
    let currency_sign = get_option_enum(vm, host, options, "currencySign", &["standard", "accounting"])?.unwrap_or_else(|| "standard".to_owned());
    if style == "currency" && currency.is_empty() { return Err(err(ErrorKind::TypeError, "currency is required")) }
    let unit_option = get_option_string(vm, host, options, "unit")?;
    let unit = match unit_option {
        Some(unit) => { if !well_formed_unit(&unit) { return Err(err(ErrorKind::RangeError, "invalid unit")) } unit }
        None => String::new(),
    };
    let unit_display = get_option_enum(vm, host, options, "unitDisplay", &["short", "narrow", "long"])?.unwrap_or_else(|| "short".to_owned());
    if style == "unit" && unit.is_empty() { return Err(err(ErrorKind::TypeError, "unit is required")) }
    let notation = get_option_enum(vm, host, options, "notation", &["standard", "scientific", "engineering", "compact"])?.unwrap_or_else(|| "standard".to_owned());
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?.map_or(1, |value| value as u32);
    let min_frac_opt = get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?;
    let max_frac_opt = get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?;
    let min_sig_opt = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig_opt = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let rounding_increment = get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?.map_or(1, |value| value as u32);
    const INCREMENTS: &[u32] = &[1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000];
    if !INCREMENTS.contains(&rounding_increment) { return Err(err(ErrorKind::RangeError, "invalid roundingIncrement")) }
    let rounding_mode = get_option_enum(vm, host, options, "roundingMode", &["ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfEven", "halfTrunc"])?.unwrap_or_else(|| "halfExpand".to_owned());
    let rounding_priority = get_option_enum(vm, host, options, "roundingPriority", &["auto", "morePrecision", "lessPrecision"])?.unwrap_or_else(|| "auto".to_owned());
    let trailing_zero = get_option_enum(vm, host, options, "trailingZeroDisplay", &["auto", "stripIfInteger"])?.unwrap_or_else(|| "auto".to_owned());
    if rounding_increment != 1 {
        if rounding_priority != "auto" { return Err(err(ErrorKind::TypeError, "roundingIncrement requires auto roundingPriority")) }
        if min_sig_opt.is_some() || max_sig_opt.is_some() { return Err(err(ErrorKind::TypeError, "roundingIncrement cannot be combined with significant digits")) }
    }
    let compact_display = get_option_enum(vm, host, options, "compactDisplay", &["short", "long"])?.unwrap_or_else(|| "short".to_owned());
    let use_grouping_default = if notation == "compact" { "min2" } else { "auto" };
    let use_grouping_value = option_get(vm, host, options, "useGrouping")?;
    let use_grouping = if use_grouping_value.is_undefined() { use_grouping_default.to_owned() }
        else if use_grouping_value.is_bool() { if to_bool(vm, use_grouping_value) { "always" } else { "false" }.to_owned() }
        else {
            let text = to_text(vm, use_grouping_value)?;
            let truthy = to_bool(vm, use_grouping_value);
            if text == "true" || text == "false" { use_grouping_default.to_owned() }
            else if text == "min2" || text == "auto" || text == "always" { text }
            else if !truthy || text == "false" { "false".to_owned() }
            else { return Err(err(ErrorKind::RangeError, "invalid useGrouping")) }
        };
    let sign_display = get_option_enum(vm, host, options, "signDisplay", &["auto", "always", "never", "exceptZero", "negative"])?.unwrap_or_else(|| "auto".to_owned());
    let (default_min_frac, default_max_frac) = match (style.as_str(), notation.as_str()) {
        ("currency", "standard") => { let digits = currency_digits(&currency); (digits, digits) }
        ("percent", _) | ("currency", "compact") => (0, 0), _ => (0, 3),
    };
    let significant = min_sig_opt.is_some() || max_sig_opt.is_some();
    let (min_frac, max_frac, min_sig, max_sig) = if significant {
        let min_sig = min_sig_opt.unwrap_or(1.0) as u32; let max_sig = max_sig_opt.unwrap_or(21.0) as u32;
        if max_sig < min_sig { return Err(err(ErrorKind::RangeError, "invalid significant digits")) }
        let min_frac = min_frac_opt.unwrap_or(default_min_frac as f64) as u32;
        let max_frac = max_frac_opt.unwrap_or(default_max_frac as f64) as u32;
        if max_frac < min_frac { return Err(err(ErrorKind::RangeError, "invalid fraction digits")) }
        if rounding_priority == "auto" { (0, 0, min_sig, max_sig) } else { (min_frac, max_frac, min_sig, max_sig) }
    } else {
        let mut min_frac = min_frac_opt.unwrap_or(default_min_frac as f64) as u32;
        let mut max_frac = max_frac_opt.unwrap_or(default_max_frac as f64) as u32;
        if min_frac_opt.is_none() { min_frac = min_frac.min(max_frac); }
        if max_frac_opt.is_none() { max_frac = max_frac.max(min_frac); }
        if max_frac < min_frac { return Err(err(ErrorKind::RangeError, "invalid fraction digits")) }
        if rounding_increment != 1 && max_frac != min_frac { return Err(err(ErrorKind::RangeError, "roundingIncrement requires equal fraction digits")) }
        (min_frac, max_frac, 0, 0)
    };
    let mut resolved_locale = super::resolved_locale_id(&parsed);
    resolved_locale.keywords.retain(|(key, _)| key == "nu");
    if resolved_locale.keyword("nu").is_some_and(|nu| !is_supported_numbering_system(&nu) || nu != numbering_system) {
        resolved_locale.remove_keyword("nu");
    }
    let resolved_locale = resolved_locale.to_string();
    let config = Config { locale: resolved_locale, numbering_system, style, currency, currency_display, currency_sign, unit, unit_display, min_int, min_frac, max_frac, min_sig, max_sig, use_grouping, notation, compact_display, sign_display, rounding_increment, rounding_mode, rounding_priority, trailing_zero };
    finish_instance(vm, receiver, BRAND_NUMBER_FORMAT, &config.encode())
}

fn format_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?;
    make_bound_function(vm, id, BOUND_SLOT, number_format_format_call, this, "", 1)
}
fn number_format_format_call(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?;
    let config = Config::decode(&state); format_value(vm, &config, arg(args, 0))
}
fn format_value(vm: &mut Vm, config: &Config, value: Value) -> R<Value> {
    let (parts, _) = format_parts(vm, config, value)?;
    let joined: String = parts.iter().map(|(_, text)| text.as_str()).collect(); Ok(sval(vm, &joined))
}

#[derive(Clone, Debug)]
enum Special { Nan, Inf }
#[derive(Clone, Debug)]
struct ParsedValue { negative: bool, special: Option<Special>, dec: Decimal, approx: f64 }

fn zero_decimal() -> Decimal { Decimal { digits: vec![0], point: 1 } }

fn parse_math_value(vm: &mut Vm, value: Value) -> R<ParsedValue> {
    if let Some(id) = value.as_bigint() {
        let text = vm.heap.bigint(id).map(|big| big.to_string()).unwrap_or_else(|| "0".to_owned());
        let negative = text.starts_with('-');
        let body = text.strip_prefix('-').unwrap_or(&text);
        let dec = parse_decimal_text(body).unwrap_or_else(zero_decimal);
        let approx = decimal_to_f64(&dec) * if negative { -1.0 } else { 1.0 };
        return Ok(ParsedValue { negative, special: None, dec, approx })
    }
    if value.is_string() {
        let text = to_text(vm, value)?;
        let trimmed = text.trim();
        if trimmed == "NaN" { return Ok(ParsedValue { negative: false, special: Some(Special::Nan), dec: zero_decimal(), approx: f64::NAN }) }
        let (negative, body) = if let Some(rest) = trimmed.strip_prefix('-') { (true, rest) }
            else if let Some(rest) = trimmed.strip_prefix('+') { (false, rest) } else { (false, trimmed) };
        if body == "Infinity" {
            let approx = if negative { f64::NEG_INFINITY } else { f64::INFINITY };
            return Ok(ParsedValue { negative, special: Some(Special::Inf), dec: zero_decimal(), approx })
        }
        if let Some(dec) = parse_decimal_text(body) {
            let approx = decimal_to_f64(&dec) * if negative { -1.0 } else { 1.0 };
            return Ok(ParsedValue { negative, special: None, dec, approx })
        }
    }
    let number = to_num(vm, value)?;
    let negative = number.is_sign_negative() && !number.is_nan();
    let special = if number.is_nan() { Some(Special::Nan) } else if number.is_infinite() { Some(Special::Inf) } else { None };
    let dec = if special.is_some() { zero_decimal() } else { parse_decimal_text(&number_to_string(number.abs(), 10)).unwrap_or_else(zero_decimal) };
    Ok(ParsedValue { negative, special, dec, approx: number })
}

fn format_parts(vm: &mut Vm, config: &Config, value: Value) -> R<(Vec<(String, String)>, f64)> {
    let parsed = parse_math_value(vm, value)?;
    Ok((format_parsed_parts(config, &parsed), parsed.approx))
}

fn format_parsed_parts(config: &Config, parsed: &ParsedValue) -> Vec<(String, String)> {
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut before_sign: Vec<(String, String)> = Vec::new();
    let is_nan = matches!(parsed.special, Some(Special::Nan));
    let is_inf = matches!(parsed.special, Some(Special::Inf));
    if is_nan || is_inf {
        let sign_kind = if is_nan { if config.sign_display == "always" { Some("plusSign") } else { None } }
            else if config.sign_display == "never" { None }
            else if parsed.negative { Some("minusSign") }
            else if matches!(config.sign_display.as_str(), "always" | "exceptZero") { Some("plusSign") }
            else { None };
        if let Some(kind) = sign_kind { parts.push((kind.to_owned(), if kind == "minusSign" { "-" } else { "+" }.to_owned())); }
        let map = digit_map(&config.numbering_system);
        let parsed_locale = canonicalize_tag(&config.locale);
        let traditional_chinese = parsed_locale.as_ref().is_some_and(|locale| locale.language == "zh" && locale.region.as_deref() == Some("TW"));
        let (kind, text) = if is_nan { ("nan", if traditional_chinese { "非數值".to_owned() } else { "NaN".to_owned() }) } else { ("infinity", localize_digits("∞", &map)) };
        parts.push((kind.to_owned(), text));
        if config.style == "percent" { parts.push(("percentSign".to_owned(), "%".to_owned())); }
        return parts;
    }
    let negative = parsed.negative;
    let mut working_dec = parsed.dec.clone();
    let mut working_approx = parsed.approx.abs();
    let mut prefix: Vec<(String, String)> = Vec::new(); let mut suffix: Vec<(String, String)> = Vec::new();
    let mut notation_parts: Vec<(String, String)> = Vec::new();
    let mut number_config = config.clone();
    if config.style == "percent" { working_dec.point += 2; working_approx *= 100.0; suffix.push(("percentSign".to_owned(), "%".to_owned())); }
    if config.notation == "compact" && working_approx >= 1000.0 {
        let parsed_locale = canonicalize_tag(&config.locale);
        let language = parsed_locale.as_ref().map(|locale| locale.language.as_str()).unwrap_or("en");
        let region = parsed_locale.as_ref().and_then(|locale| locale.region.clone()).unwrap_or_default();
        let indian = language == "en" && region == "IN";
        let mut scaled = false;
        if language == "de" {
            if config.compact_display == "long" {
                let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(3, 12);
                working_approx /= 10f64.powi(exponent); working_dec.point -= exponent;
                let long = match exponent { 3 => "Tausend", 6 => "Millionen", 9 => "Milliarden", _ => "Billionen" };
                suffix.push(("literal".to_owned(), " ".to_owned())); suffix.push(("compact".to_owned(), long.to_owned()));
                scaled = true;
            } else if working_approx >= 1_000_000.0 {
                let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(6, 12);
                working_approx /= 10f64.powi(exponent); working_dec.point -= exponent;
                let short = match exponent { 6 => "Mio.", 9 => "Mrd.", _ => "Bio." };
                suffix.push(("literal".to_owned(), "\u{a0}".to_owned())); suffix.push(("compact".to_owned(), short.to_owned()));
                scaled = true;
            }
        } else if language == "ja" || language == "ko" || language == "zh" {
            let candidate = if language == "ko" {
                if working_approx >= 1e12 { Some((12, "조")) } else if working_approx >= 1e8 { Some((8, "억")) } else if working_approx >= 1e4 { Some((4, "만")) } else { Some((3, "천")) }
            } else if working_approx >= 1e8 { Some((8, "億")) } else if working_approx >= 1e4 { Some((4, if region == "TW" { "萬" } else { "万" })) } else { None };
            if let Some((exponent, marker)) = candidate {
                working_approx /= 10f64.powi(exponent); working_dec.point -= exponent;
                suffix.push(("compact".to_owned(), marker.to_owned()));
                scaled = true;
            }
        } else if indian && working_approx >= 100_000.0 {
            working_approx /= 100_000.0; working_dec.point -= 5;
            suffix.push(("compact".to_owned(), "L".to_owned()));
            scaled = true;
        }
        if !scaled && (language == "en" || (language != "de" && language != "ja" && language != "ko" && language != "zh")) {
            let exponent = ((working_approx.log10() / 3.0).floor() as i32 * 3).clamp(3, 12);
            working_approx /= 10f64.powi(exponent);
            working_dec.point -= exponent;
            let short = match exponent { 3 => "K", 6 => "M", 9 => "B", _ => "T" };
            let long = match exponent { 3 => "thousand", 6 => "million", 9 => "billion", _ => "trillion" };
            if config.compact_display == "long" { suffix.push(("literal".to_owned(), " ".to_owned())); suffix.push(("compact".to_owned(), long.to_owned())); }
            else { suffix.push(("compact".to_owned(), short.to_owned())); }
        }
        let max_frac = compact_max_frac(working_approx); number_config.min_frac = 0; number_config.max_frac = max_frac; number_config.min_sig = 0; number_config.max_sig = 0;
    } else if config.notation == "scientific" || config.notation == "engineering" {
        let exponent = if working_approx == 0.0 { 0 }
            else if config.notation == "engineering" { (working_approx.log10() / 3.0).floor() as i32 * 3 }
            else { working_approx.log10().floor() as i32 };
        working_approx = if working_approx == 0.0 { 0.0 } else { working_approx / 10f64.powi(exponent) };
        working_dec.point -= exponent;
        if number_config.min_sig == 0 && number_config.max_sig == 0 { number_config.min_frac = 0; number_config.max_frac = 3; }
        notation_parts.push(("exponentSeparator".to_owned(), "E".to_owned()));
        if exponent < 0 { notation_parts.push(("exponentMinusSign".to_owned(), "-".to_owned())); }
        notation_parts.push(("exponentInteger".to_owned(), exponent.abs().to_string()));
    }
    if config.notation == "compact" && working_approx < 1000.0 {
        let max_frac = compact_max_frac(working_approx); number_config.min_frac = 0; number_config.max_frac = max_frac; number_config.min_sig = 0; number_config.max_sig = 0;
    }
    let (number_parts, rounded_zero) = format_number_parts(&number_config, &working_dec, negative);
    let location = canonicalize_tag(&config.locale);
    let language = location.as_ref().map(|locale| locale.language.as_str()).unwrap_or("en");
    let accounting_locale = matches!(language, "en" | "zh" | "ja" | "ko");
    let sign_kind: Option<&str> = match config.sign_display.as_str() {
        "never" => None,
        "always" => Some(if negative { "minusSign" } else { "plusSign" }),
        "exceptZero" => if rounded_zero { None } else if negative { Some("minusSign") } else { Some("plusSign") },
        "negative" => if negative && !rounded_zero { Some("minusSign") } else { None },
        _ => if negative { Some("minusSign") } else { None },
    };
    let accounting = config.currency_sign == "accounting" && accounting_locale && sign_kind == Some("minusSign");
    if accounting { prefix.push(("literal".to_owned(), "(".to_owned())); suffix.push(("literal".to_owned(), ")".to_owned())); }
    if config.style == "currency" {
        let (symbol, is_code) = currency_display_text(config);
        let western_prefix = matches!(language, "en" | "zh" | "ja" | "ko");
        if is_code || (western_prefix && symbol != config.currency) {
            prefix.push(("currency".to_owned(), symbol.clone()));
            if is_code && !symbol.is_empty() { prefix.push(("literal".to_owned(), " ".to_owned())); }
        } else {
            suffix.insert(0, ("currency".to_owned(), symbol));
            if !western_prefix { suffix.insert(0, ("literal".to_owned(), "\u{a0}".to_owned())); }
        }
    }
    if config.style == "unit" {
        if let Some((before, unit_suffix)) = localized_unit(config) {
            before_sign = before; suffix.extend(unit_suffix);
        } else {
            let (unit_text, space) = unit_display_text(config, parsed.approx.abs() == 1.0);
            if space { suffix.push(("literal".to_owned(), " ".to_owned())); }
            suffix.push(("unit".to_owned(), unit_text));
        }
    }
    parts.extend(before_sign);
    if let Some(kind) = sign_kind && !accounting {
        parts.push((kind.to_owned(), if kind == "minusSign" { "-" } else { "+" }.to_owned()));
    }
    parts.extend(prefix); parts.extend(number_parts); parts.extend(notation_parts); parts.extend(suffix);
    parts
}
type UnitParts = (Vec<(String, String)>, Vec<(String, String)>);
fn localized_unit(config: &Config) -> Option<UnitParts> {
    if config.unit != "kilometer-per-hour" { return None }
    let parsed = canonicalize_tag(&config.locale);
    let language = parsed.as_ref().map(|locale| locale.language.as_str()).unwrap_or("en");
    let region = parsed.as_ref().and_then(|locale| locale.region.clone()).unwrap_or_default();
    let literal = |text: &str| ("literal".to_owned(), text.to_owned());
    let unit = |text: &str| ("unit".to_owned(), text.to_owned());
    match language {
        "de" => Some((Vec::new(), vec![literal(" "), unit(if config.unit_display == "long" { "Kilometer pro Stunde" } else { "km/h" })])),
        "ja" => if config.unit_display == "long" {
            Some((vec![unit("時速"), literal(" ")], vec![literal(" "), unit("キロメートル")]))
        } else { Some((Vec::new(), vec![literal(" "), unit("km/h")])) },
        "zh" if region == "TW" => if config.unit_display == "long" {
            Some((vec![unit("每小時"), literal(" ")], vec![literal(" "), unit("公里")]))
        } else { Some((Vec::new(), vec![literal(" "), unit("公里/小時")])) },
        "ko" => if config.unit_display == "long" {
            Some((vec![unit("시속"), literal(" ")], vec![unit("킬로미터")]))
        } else { Some((Vec::new(), vec![unit("km/h")])) },
        _ => None,
    }
}
fn compact_max_frac(value: f64) -> u32 {
    if value <= 0.0 { return 0 }
    (1 - value.log10().floor() as i32).clamp(0, 100) as u32
}
fn currency_display_text(config: &Config) -> (String, bool) {
    if config.currency_display == "code" { return (config.currency.clone(), true) }
    if config.currency_display == "name" {
        let name = match config.currency.as_str() { "USD" => "US dollars", "EUR" => "euros", "GBP" => "British pounds", "JPY" => "Japanese yen", "CNY" => "Chinese yuan", "INR" => "Indian rupees", "KRW" => "South Korean won", _ => return (config.currency.clone(), true) };
        return (name.to_owned(), false);
    }
    let locale = canonicalize_tag(&config.locale);
    let language = locale.as_ref().map(|value| value.language.as_str()).unwrap_or("en");
    let symbol = match config.currency.as_str() {
        "USD" if matches!(language, "ko" | "zh") => "US$",
        "USD" => "$", "EUR" => "€", "GBP" => "£", "JPY" => "¥", "CNY" => "CN¥", "INR" => "₹", "KRW" => "₩", "AUD" => "A$", "CAD" => "CA$", "CHF" => "CHF", "XTS" => "XTS",
        _ => return (config.currency.clone(), true),
    };
    (symbol.to_owned(), false)
}
fn unit_display_text(config: &Config, one: bool) -> (String, bool) {
    let plural = |name: &str| -> String {
        if one { return name.to_owned() }
        match name {
            "kilometer" => "kilometers", "meter" => "meters", "hour" => "hours", "second" => "seconds",
            "minute" => "minutes", "day" => "days", "percent" => "percent", "year" => "years",
            "month" => "months", "week" => "weeks", "millisecond" => "milliseconds", "microsecond" => "microseconds",
            "nanosecond" => "nanoseconds", "gram" => "grams", "kilogram" => "kilograms", "liter" => "liters",
            "mile" => "miles", "foot" => "feet", "inch" => "inches", "yard" => "yards", "pound" => "pounds",
            "ounce" => "ounces", other => other,
        }.to_owned()
    };
    let short_standalone = |unit: &str| -> String {
        match unit {
            "kilometer" => "km", "meter" => "m", "hour" => "hr", "second" => "sec", "minute" => "min", "day" => if one { "day" } else { "days" },
            "week" => "wk", "month" => "mo", "year" => "yr", "percent" => "%", "liter" => "L", "gram" => "g", "kilogram" => "kg", "celsius" => "°C", "fahrenheit" => "°F",
            "mile" => "mi", "foot" => "ft", "inch" => "in", "yard" => "yd", "pound" => "lb", "ounce" => "oz", other => other,
        }.to_owned()
    };
    let short_compound = |unit: &str| -> String {
        match unit {
            "kilometer" => "km", "meter" => "m", "hour" => "h", "second" => "s", "minute" => "min", "day" => "day",
            "week" => "wk", "month" => "mo", "year" => "yr", "percent" => "%", "liter" => "L", "gram" => "g", "kilogram" => "kg",
            "celsius" => "°C", "fahrenheit" => "°F", "mile" => "mi", "foot" => "ft", "inch" => "in", "yard" => "yd", "pound" => "lb", "ounce" => "oz", other => other,
        }.to_owned()
    };
    let unit = config.unit.as_str();
    let text = if let Some((left, right)) = unit.split_once("-per-") {
        match config.unit_display.as_str() { "long" => format!("{} per {}", plural(left), right), _ => format!("{}/{}", short_compound(left), short_compound(right)) }
    } else { match config.unit_display.as_str() { "long" => plural(unit), _ => short_standalone(unit) } };
    (text, config.unit_display != "narrow" && unit != "percent")
}

// Numeric decimal formatting.

#[derive(Clone, Debug)]
struct Decimal { digits: Vec<u8>, point: i32 }
fn parse_decimal_text(text: &str) -> Option<Decimal> {
    let text = text.trim();
    let rest = text.strip_prefix('-').or_else(|| text.strip_prefix('+')).unwrap_or(text);
    let (mantissa, exponent) = match rest.find(['e', 'E']) { Some(pos) => (&rest[..pos], rest[pos + 1..].parse::<i32>().ok()?), None => (rest, 0) };
    let mut digits = Vec::new(); let mut point = None;
    for ch in mantissa.chars() {
        if ch == '.' { if point.is_some() { return None } point = Some(digits.len() as i32); }
        else if ch.is_ascii_digit() { digits.push(ch as u8 - b'0'); } else { return None }
    }
    let mut point = point.unwrap_or(digits.len() as i32) + exponent;
    let first = digits.iter().position(|&d| d != 0).unwrap_or(digits.len());
    if first == digits.len() { return Some(Decimal { digits: vec![0], point: 1 }) }
    digits.drain(..first); point -= first as i32;
    while digits.len() > 1 && digits.last() == Some(&0) { digits.pop(); }
    Some(Decimal { digits, point })
}
fn round_decimal(dec: &mut Decimal, keep: i32, mode: &str, positive: bool) {
    if dec.digits.len() == 1 && dec.digits[0] == 0 { return }
    let len = dec.digits.len() as i32;
    if keep >= len { return }
    let round_digit = if keep >= 0 && (keep as usize) < dec.digits.len() { Some(dec.digits[keep as usize]) } else { Some(0) };
    let rest_nonzero = if keep >= 0 && (keep as usize) < dec.digits.len() { dec.digits[(keep as usize + 1)..].iter().any(|&d| d != 0) } else { dec.digits.iter().any(|&d| d != 0) };
    let last_kept = if keep > 0 && (keep as usize - 1) < dec.digits.len() { dec.digits[keep as usize - 1] } else { 0 };
    let digit = round_digit.unwrap_or(0); let (gt, eq) = (digit > 5, digit == 5);
    let up = match mode {
        "trunc" => false, "expand" => digit > 0 || rest_nonzero,
        "ceil" => positive && (digit > 0 || rest_nonzero), "floor" => !positive && (digit > 0 || rest_nonzero),
        "halfExpand" => gt || eq, "halfTrunc" => gt, "halfEven" => gt || (eq && (rest_nonzero || last_kept % 2 == 1)),
        "halfCeil" => gt || (eq && (rest_nonzero || positive)), "halfFloor" => gt || (eq && (rest_nonzero || !positive)), _ => gt || eq,
    };
    if keep <= 0 {
        if keep == 0 && up { let new_point = dec.point - keep + 1; dec.digits = vec![1]; dec.point = new_point; }
        else { dec.digits = vec![0]; dec.point = 1; }
        return;
    }
    let keep_usize = keep as usize; dec.digits.truncate(keep_usize);
    if up {
        let mut idx = keep_usize;
        loop {
            if idx == 0 { dec.digits.insert(0, 1); dec.point += 1; break }
            idx -= 1;
            if dec.digits[idx] < 9 { dec.digits[idx] += 1; break }
            dec.digits[idx] = 0;
        }
    }
    while dec.digits.len() > 1 && dec.digits.last() == Some(&0) { dec.digits.pop(); }
}
pub(super) fn locale_separators(locale: &str) -> (String, String, bool) {
    let parsed = canonicalize_tag(locale);
    let language = parsed.as_ref().map(|l| l.language.as_str()).unwrap_or("en");
    let region = parsed.as_ref().and_then(|l| l.region.clone()).unwrap_or_default();
    if language == "pt" && region == "PT" { return (",".to_owned(), "\u{a0}".to_owned(), false) }
    if language == "pl" { return (",".to_owned(), "\u{a0}".to_owned(), false) }
    let (decimal, group) = match language {
        "de" | "fr" | "es" | "it" | "pt" | "nl" | "cs" | "sk" | "hu" | "ro" | "id" | "vi" | "tr" | "da" | "fi" | "no" | "nb" | "nn" | "sv" | "is" | "hr" | "sr" | "sl" => (",", "."),
        "ar" | "fa" | "ur" | "ps" => ("\u{66b}", "\u{66c}"), _ => (".", ","),
    };
    (decimal.to_owned(), group.to_owned(), language == "en" && region == "IN")
}
fn format_number_parts(config: &Config, value: &Decimal, negative: bool) -> (Vec<(String, String)>, bool) {
    let (decimal_sep, group_sep, indian) = locale_separators(&config.locale);
    let map = digit_map(&config.numbering_system);
    let mut dec = value.clone();
    if dec.digits.len() == 1 && dec.digits[0] == 0 { dec.point = 1; }
    let uses_sig = config.max_sig > 0;
    let uses_frac = config.min_frac > 0 || config.max_frac > 0 || config.rounding_priority != "auto";
    let mut keep_sig: Option<i32> = None; let mut keep_frac: Option<i32> = None;
    if uses_sig { keep_sig = Some(config.max_sig as i32); }
    if uses_frac || !uses_sig { keep_frac = Some(dec.point + config.max_frac as i32); }
    let (keep, family_sig) = match (keep_sig, keep_frac) {
        (Some(sig), Some(frac)) => match config.rounding_priority.as_str() {
            "morePrecision" => if sig >= frac { (Some(sig), true) } else { (Some(frac), false) },
            "lessPrecision" => if sig <= frac { (Some(sig), true) } else { (Some(frac), false) },
            _ => (Some(sig), true),
        },
        (Some(sig), None) => (Some(sig), true),
        (None, Some(frac)) => (Some(frac), false),
        (None, None) => (None, false),
    };
    if let Some(keep) = keep {
        if config.rounding_increment > 1 && config.max_sig == 0 {
            quantize_increment(&mut dec, config.rounding_increment, config.max_frac, negative, &config.rounding_mode);
        } else {
            round_decimal(&mut dec, keep, &config.rounding_mode, !negative);
        }
    }
    let rounded_zero = dec.digits.len() == 1 && dec.digits[0] == 0;
    let digits_len = dec.digits.len() as i32; let point = dec.point;
    let mut int_digits = if point <= 0 { "0".to_owned() }
        else if point >= digits_len {
            let mut text: String = dec.digits.iter().map(|digit| (b'0' + digit) as char).collect();
            text.push_str(&"0".repeat((point - digits_len) as usize)); text
        } else { dec.digits[..point as usize].iter().map(|digit| (b'0' + digit) as char).collect() };
    let mut frac_digits = if point >= digits_len { String::new() }
        else if point < 0 {
            let mut text = "0".repeat((-point) as usize);
            for digit in &dec.digits { text.push((b'0' + digit) as char); } text
        } else { dec.digits[point as usize..].iter().map(|digit| (b'0' + digit) as char).collect() };
    while int_digits.len() < config.min_int as usize { int_digits.insert(0, '0'); }
    if uses_sig && family_sig {
        let mut sig_count = 0usize; let mut seen = false;
        for ch in int_digits.chars() { seen = seen || ch != '0'; if seen { sig_count += 1; } }
        if !seen { sig_count = 1; }
        for ch in frac_digits.chars() { seen = seen || ch != '0'; if seen { sig_count += 1; } }
        while sig_count < config.min_sig as usize { frac_digits.push('0'); sig_count += 1; }
        if frac_digits.is_empty() && int_digits == "0" && config.min_sig > 1 { for _ in 1..config.min_sig { frac_digits.push('0'); } }
    } else {
        while frac_digits.len() < config.min_frac as usize { frac_digits.push('0'); }
    }
    if config.trailing_zero == "stripIfInteger" && frac_digits.chars().all(|c| c == '0') { frac_digits.clear(); }
    let localize = |text: &str| localize_digits(text, &map);
    let mut parts: Vec<(String, String)> = Vec::new();
    let polish_min2 = config.locale.split('-').next() == Some("pl");
    let grouping = match config.use_grouping.as_str() { "false" => false, "always" => int_digits.len() > 3, "min2" => int_digits.len() > 4, _ => int_digits.len() > if polish_min2 { 4 } else { 3 } };
    let groups: Vec<&str> = if grouping { split_groups(&int_digits, indian) } else { vec![int_digits.as_str()] };
    for (index, group) in groups.iter().enumerate() {
        if index > 0 { parts.push(("group".to_owned(), group_sep.clone())); }
        parts.push(("integer".to_owned(), localize(group)));
    }
    if !frac_digits.is_empty() { parts.push(("decimal".to_owned(), decimal_sep)); parts.push(("fraction".to_owned(), localize(&frac_digits))); }
    (parts, rounded_zero)
}
fn split_groups(int_digits: &str, indian: bool) -> Vec<&str> {
    let len = int_digits.len(); let mut groups = Vec::new();
    if indian {
        if len > 3 {
            groups.push(&int_digits[len - 3..]); let mut end = len - 3;
            while end > 2 { end -= 2; groups.push(&int_digits[end..end + 2]); }
            if end > 0 { groups.push(&int_digits[..end]); }
            groups.reverse(); return groups;
        }
        return vec![int_digits];
    }
    let mut end = len;
    while end > 3 { groups.push(&int_digits[end - 3..end]); end -= 3; }
    groups.push(&int_digits[..end]); groups.reverse(); groups
}
fn decimal_scaled_int(dec: &Decimal, max_frac: u32) -> Option<i128> {
    let shift = dec.point + max_frac as i32 - dec.digits.len() as i32;
    let mut text: String = dec.digits.iter().map(|digit| (b'0' + digit) as char).collect();
    if shift >= 0 { text.push_str(&"0".repeat(shift as usize)); }
    else {
        let cut = (-shift) as usize;
        if cut >= text.len() { text = "0".to_owned(); }
        else { text.truncate(text.len() - cut); }
    }
    text.parse::<i128>().ok()
}
fn quantize_increment(dec: &mut Decimal, increment: u32, max_frac: u32, negative: bool, mode: &str) {
    if max_frac > 18 { return }
    let _ = decimal_scaled_int(dec, max_frac);
    let mut digits: i128 = 0;
    for digit in &dec.digits {
        let Some(next) = digits.checked_mul(10).and_then(|value| value.checked_add(i128::from(*digit))) else { return };
        digits = next;
    }
    let k = dec.point - dec.digits.len() as i32 + max_frac as i32;
    let inc = i128::from(increment);
    let (numerator, denominator) = if k >= 0 {
        let Some(pow) = 10i128.checked_pow(k as u32) else { return };
        let Some(numerator) = digits.checked_mul(pow) else { return };
        (numerator, inc)
    } else if k >= -38 {
        let Some(pow) = 10i128.checked_pow((-k) as u32) else { return };
        let Some(denominator) = inc.checked_mul(pow) else { return };
        (digits, denominator)
    } else { return };
    let mut quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder == 0 {
        let Some(scaled) = quotient.checked_mul(inc) else { return };
        if let Some(parsed) = parse_decimal_text(&format!("{scaled}e-{max_frac}")) { *dec = parsed; }
        return;
    }
    let double = remainder * 2;
    let round_up = match mode {
        "ceil" => !negative, "floor" => negative, "expand" => true, "trunc" => false,
        "halfTrunc" => double > denominator,
        "halfEven" => double > denominator || (double == denominator && quotient % 2 != 0),
        "halfCeil" => double > denominator || (double == denominator && !negative),
        "halfFloor" => double > denominator || (double == denominator && negative),
        _ => double >= denominator,
    };
    if round_up { quotient += 1; }
    let Some(scaled) = quotient.checked_mul(inc) else { return };
    if let Some(parsed) = parse_decimal_text(&format!("{scaled}e-{max_frac}")) { *dec = parsed; }
}
fn decimal_to_f64(dec: &Decimal) -> f64 {
    let mut out = 0.0;
    for (index, digit) in dec.digits.iter().enumerate() { out += f64::from(*digit) * 10f64.powi(dec.point - 1 - index as i32); }
    out
}

// DurationFormat access to NumberFormat parts.

pub(super) struct UnitFormatSpec<'a> { pub locale: &'a str, pub numbering_system: &'a str, pub unit: Option<&'a str>, pub unit_display: &'a str, pub min_int: u32, pub min_frac: u32, pub max_frac: u32, pub use_grouping: bool, pub rounding_mode: &'a str, pub sign_display: &'a str }

pub(super) fn format_parts_for(vm: &mut Vm, spec: &UnitFormatSpec<'_>, value: Value) -> R<Vec<(String, String)>> {
    let config = Config {
        locale: spec.locale.to_owned(), numbering_system: spec.numbering_system.to_owned(),
        style: if spec.unit.is_some() { "unit" } else { "decimal" }.to_owned(),
        currency: String::new(), currency_display: "symbol".to_owned(), currency_sign: "standard".to_owned(),
        unit: spec.unit.unwrap_or("").to_owned(), unit_display: spec.unit_display.to_owned(),
        min_int: spec.min_int, min_frac: spec.min_frac, max_frac: spec.max_frac, min_sig: 0, max_sig: 0,
        use_grouping: if spec.use_grouping { "auto" } else { "false" }.to_owned(),
        notation: "standard".to_owned(), compact_display: "short".to_owned(),
        sign_display: spec.sign_display.to_owned(), rounding_increment: 1,
        rounding_mode: spec.rounding_mode.to_owned(), rounding_priority: "auto".to_owned(), trailing_zero: "auto".to_owned(),
    };
    let (parts, _) = format_parts(vm, &config, value)?;
    Ok(parts)
}

// DurationFormat.

fn duration_style_values(unit: &str) -> &'static [&'static str] {
    match unit {
        "hours" | "minutes" | "seconds" => &["long", "short", "narrow", "numeric", "2-digit"],
        "milliseconds" | "microseconds" | "nanoseconds" => &["long", "short", "narrow", "numeric"],
        _ => &["long", "short", "narrow"],
    }
}

fn duration_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, duration_format_ctor, "DurationFormat", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering_option = get_option_string(vm, host, options, "numberingSystem")?;
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu") && is_supported_numbering_system(&nu) { numbering_system = nu; }
    if let Some(nu) = numbering_option {
        let lower = nu.to_ascii_lowercase();
        if !valid_type_value(&lower) { return Err(err(ErrorKind::RangeError, "invalid numberingSystem")) }
        if is_supported_numbering_system(&lower) { numbering_system = lower; }
    }
    let style = get_option_enum(vm, host, options, "style", &["long", "short", "narrow", "digital"])?.unwrap_or_else(|| "short".to_owned());
    let mut unit_styles: Vec<String> = Vec::new(); let mut displays: Vec<String> = Vec::new(); let mut prev_numeric = false;
    let mut hours_auto_explicit = false;
    for unit in DURATION_UNITS {
        let mut allowed: Vec<&str> = duration_style_values(unit).to_vec();
        if style == "digital" && matches!(unit, "hours" | "minutes" | "seconds") { allowed.push("numeric"); allowed.push("2-digit"); }
        let chosen = get_option_enum(vm, host, options, unit, &allowed)?;
        let display_option = get_option_enum(vm, host, options, &format!("{unit}Display"), &["auto", "always"])?;
        if unit == "hours" && display_option.as_deref() == Some("auto") { hours_auto_explicit = true; }
        let display = match &display_option {
            Some(value) => value.clone(),
            None if unit == "minutes" && style == "digital" && hours_auto_explicit => "always".to_owned(),
            None => if chosen.is_some() { "always".to_owned() } else { "auto".to_owned() },
        };
        let mut resolved = match chosen {
            Some(value) => value,
            None => {
                if prev_numeric { if matches!(unit, "minutes" | "seconds") { "2-digit".to_owned() } else if matches!(unit, "milliseconds" | "microseconds" | "nanoseconds") { "numeric".to_owned() } else { "short".to_owned() } }
                else if style == "digital" && matches!(unit, "hours" | "minutes" | "seconds") { if unit == "hours" { "numeric".to_owned() } else { "2-digit".to_owned() } }
                else if style == "digital" && matches!(unit, "milliseconds" | "microseconds" | "nanoseconds") { "numeric".to_owned() }
                else if style == "digital" { "short".to_owned() } else { style.clone() }
            }
        };
        if prev_numeric && matches!(unit, "minutes" | "seconds") && resolved == "numeric" { resolved = "2-digit".to_owned(); }
        if prev_numeric && matches!(resolved.as_str(), "long" | "short" | "narrow") { return Err(err(ErrorKind::RangeError, "invalid unit style ordering")) }
        prev_numeric = matches!(resolved.as_str(), "numeric" | "2-digit");
        unit_styles.push(resolved); displays.push(display);
    }
    let fractional = get_option_number(vm, host, options, "fractionalDigits", 0.0, 9.0)?.map(|value| value as u32);
    let mut resolved = super::resolved_locale_id(&parsed);
    resolved.keywords.retain(|(key, _)| key == "nu");
    if resolved.keyword("nu").is_some_and(|nu| !is_supported_numbering_system(&nu) || nu != numbering_system) { resolved.remove_keyword("nu"); }
    let mut fields = vec![resolved.to_string(), numbering_system, style, fractional.map(|v| v.to_string()).unwrap_or_default()];
    for index in 0..DURATION_UNITS.len() { fields.push(unit_styles[index].clone()); fields.push(displays[index].clone()); }
    finish_instance(vm, receiver, BRAND_DURATION_FORMAT, &join_fields(&fields))
}

fn format_parsed_duration(vm: &mut Vm, host: Host<'_>, state: &str, input: Value) -> R<Vec<(String, String, Option<String>)>> {
    let fields = split_fields(state);
    let values = duration_values(vm, host, input)?;
    let any_negative = values.iter().any(|value| *value < 0.0);
    let locale = fields.first().cloned().unwrap_or_else(|| "en".to_owned());
    let numbering = fields.get(1).cloned().unwrap_or_else(|| "latn".to_owned());
    let style = fields.get(2).cloned().unwrap_or_else(|| "short".to_owned());
    let fractional_digits: Option<u32> = fields.get(3).filter(|text| !text.is_empty()).and_then(|text| text.parse().ok());
    let unit_styles: Vec<String> = (0..DURATION_UNITS.len()).map(|index| fields.get(4 + index * 2).cloned().unwrap_or_else(|| "short".to_owned())).collect();
    let displays: Vec<String> = (0..DURATION_UNITS.len()).map(|index| fields.get(5 + index * 2).cloned().unwrap_or_else(|| "auto".to_owned())).collect();
    let mut result: Vec<Vec<(String, String, Option<String>)>> = Vec::new();
    let mut need_separator = false; let mut display_negative_sign = true;
    for index in 0..DURATION_UNITS.len() {
        let unit = DURATION_UNITS[index]; let singular = unit.trim_end_matches('s');
        let unit_style = unit_styles[index].as_str(); let display = displays[index].as_str();
        let mut value = values[index];
        let numeric_style = unit_style == "numeric" || unit_style == "2-digit";
        let next_style = unit_styles.get(index + 1).map(String::as_str);
        let mut combined_text: Option<String> = None;
        let mut combined_zero = false;
        let mut max_frac = 3u32; let mut min_frac = 0u32; let mut rounding_mode = "halfExpand";
        if matches!(index, 6..=8) && next_style == Some("numeric") {
            let exponent = match index { 6 => 9, 7 => 6, _ => 3 };
            combined_text = Some(duration_fractional_text(&values, exponent));
            combined_zero = match index {
                6 => values[7] == 0.0 && values[8] == 0.0 && values[9] == 0.0 && values[6] == 0.0,
                7 => values[8] == 0.0 && values[9] == 0.0 && values[7] == 0.0,
                _ => values[9] == 0.0 && values[8] == 0.0,
            };
            max_frac = fractional_digits.unwrap_or(9); min_frac = fractional_digits.unwrap_or(0); rounding_mode = "trunc";
        }
        let display_required = index == 5 && need_separator
            && (displays.get(6).map(String::as_str) == Some("always") || values[6] != 0.0 || values[7] != 0.0 || values[8] != 0.0 || values[9] != 0.0);
        let value_is_zero = if combined_text.is_some() { combined_zero } else { value == 0.0 };
        if value_is_zero && display == "auto" && !display_required { continue }
        let sign_display = if display_negative_sign {
            display_negative_sign = false;
            if value_is_zero && any_negative { value = -0.0; }
            "auto"
        } else { "never" };
        let value_arg = match &combined_text { Some(text) => sval(vm, text), None => Value::from_number(value) };
        let spec = UnitFormatSpec {
            locale: &locale, numbering_system: &numbering,
            unit: if numeric_style { None } else { Some(singular) },
            unit_display: if numeric_style { "short" } else { unit_style },
            min_int: if unit_style == "2-digit" { 2 } else { 1 },
            min_frac, max_frac, use_grouping: !numeric_style, rounding_mode,
            sign_display,
        };
        let parts = format_parts_for(vm, &spec, value_arg)?;
        let with_unit: Vec<(String, String, Option<String>)> = parts.into_iter().map(|(kind, text)| (kind, text, Some(singular.to_owned()))).collect();
        if !need_separator {
            result.push(with_unit);
            if numeric_style { need_separator = true; }
        } else {
            let last = result.last_mut().ok_or_else(|| err(ErrorKind::InternalError, "duration list missing"))?;
            last.push(("literal".to_owned(), ":".to_owned(), None));
            last.extend(with_unit);
        }
        if combined_text.is_some() { break; }
    }
    let list_style = if style == "digital" { "short" } else { style.as_str() };
    let strings: Vec<String> = result.iter().map(|parts| parts.iter().map(|(_, text, _)| text.as_str()).collect::<String>()).collect();
    let rendered = list_parts(&strings, "unit", list_style, &locale);
    let mut source_iter = result.into_iter();
    let mut final_parts = Vec::new();
    for (kind, text) in rendered {
        if kind == "element" {
            if let Some(parts) = source_iter.next() { final_parts.extend(parts); }
        } else { final_parts.push((kind, text, None)); }
    }
    Ok(final_parts)
}

fn format_duration(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DURATION_FORMAT)?;
    let parts = format_parsed_duration(vm, host, &state, arg(args, 0))?;
    Ok(sval(vm, &parts.iter().map(|(_, text, _)| text.as_str()).collect::<String>()))
}

fn format_duration_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DURATION_FORMAT)?;
    let parts = format_parsed_duration(vm, host, &state, arg(args, 0))?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, unit) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let kind_value = sval(vm, &kind); vm.root_temp(kind_value); super::set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text); vm.root_temp(text_value); super::set_data_prop(vm, object, "value", text_value)?;
            if let Some(unit) = unit { let unit_value = sval(vm, &unit); vm.root_temp(unit_value); super::set_data_prop(vm, object, "unit", unit_value)?; }
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}

fn duration_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DURATION_FORMAT)?; let fields = split_fields(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); super::set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "numberingSystem", fields.get(1).map(String::as_str).unwrap_or("latn"))?; put(vm, "style", fields.get(2).map(String::as_str).unwrap_or("short"))?;
        for (index, unit) in DURATION_UNITS.iter().enumerate() { put(vm, unit, fields.get(4 + index * 2).map(String::as_str).unwrap_or("short"))?; put(vm, &format!("{unit}Display"), fields.get(5 + index * 2).map(String::as_str).unwrap_or("auto"))?; }
        if let Some(fractional) = fields.get(3) && !fractional.is_empty() { super::set_data_prop(vm, object, "fractionalDigits", Value::from_i32(fractional.parse().unwrap_or(0)))?; }
        Ok(object)
    })
}

pub(super) fn install_duration_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "DurationFormat", duration_format_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto); add_method(vm, pv, "format", format_duration, 1); add_method(vm, pv, "formatToParts", format_duration_to_parts, 1); add_method(vm, pv, "resolvedOptions", duration_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1); super::define_to_string_tag(vm, proto, "Intl.DurationFormat");
}

// Prototype and static methods.

fn resolved_options(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let value = Value::from_object(id); vm.root_temp(value);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let item = sval(vm, text); vm.root_temp(item); super::set_data_prop(vm, value, name, item) };
        put(vm, "locale", &config.locale)?; put(vm, "numberingSystem", &config.numbering_system)?; put(vm, "style", &config.style)?;
        if config.style == "currency" { put(vm, "currency", &config.currency)?; put(vm, "currencyDisplay", &config.currency_display)?; put(vm, "currencySign", &config.currency_sign)?; }
        if config.style == "unit" { put(vm, "unit", &config.unit)?; put(vm, "unitDisplay", &config.unit_display)?; }
        super::set_data_prop(vm, value, "minimumIntegerDigits", Value::from_i32(config.min_int as i32))?;
        if config.rounding_priority != "auto" || config.max_sig == 0 {
            super::set_data_prop(vm, value, "minimumFractionDigits", Value::from_i32(config.min_frac as i32))?;
            super::set_data_prop(vm, value, "maximumFractionDigits", Value::from_i32(config.max_frac as i32))?;
        }
        if config.max_sig > 0 {
            super::set_data_prop(vm, value, "minimumSignificantDigits", Value::from_i32(config.min_sig as i32))?;
            super::set_data_prop(vm, value, "maximumSignificantDigits", Value::from_i32(config.max_sig as i32))?;
        }
        if config.use_grouping == "false" { super::set_data_prop(vm, value, "useGrouping", FALSE)?; } else { put(vm, "useGrouping", &config.use_grouping)?; }
        put(vm, "notation", &config.notation)?;
        if config.notation == "compact" { put(vm, "compactDisplay", &config.compact_display)?; }
        put(vm, "signDisplay", &config.sign_display)?;
        super::set_data_prop(vm, value, "roundingIncrement", Value::from_i32(config.rounding_increment as i32))?;
        put(vm, "roundingMode", &config.rounding_mode)?; put(vm, "roundingPriority", &config.rounding_priority)?; put(vm, "trailingZeroDisplay", &config.trailing_zero)?;
        Ok(value)
    })
}
fn format_to_parts(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    let (parts, _) = format_parts(vm, &config, arg(args, 0))?; parts_to_array(vm, parts)
}
fn parts_to_array(vm: &mut Vm, parts: Vec<(String, String)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let kind_value = sval(vm, &kind); vm.root_temp(kind_value); super::set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text); vm.root_temp(text_value); super::set_data_prop(vm, object, "value", text_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn parity_separator(config: &Config) -> &'static str {
    let parsed = canonicalize_tag(&config.locale);
    let language = parsed.as_ref().map(|locale| locale.language.as_str()).unwrap_or("en");
    if language == "pt" { return " - " }
    if language == "en" && config.style == "decimal" { return "–" }
    " – "
}
fn format_range(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRange requires two values")) }
    let start = parse_math_value(vm, start_value)?; let end = parse_math_value(vm, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) { return Err(err(ErrorKind::RangeError, "formatRange cannot format NaN")) }
    let start_parts = format_parsed_parts(&config, &start); let end_parts = format_parsed_parts(&config, &end);
    if start_parts == end_parts {
        let mut parts = vec![("approximatelySign".to_owned(), "~".to_owned())];
        parts.extend(start_parts);
        return Ok(sval(vm, &concat_parts(&parts)));
    }
    let (low, high, low_parts, high_parts) = if start.approx <= end.approx { (&start, &end, start_parts, end_parts) } else { (&end, &start, end_parts, start_parts) };
    let _ = (low, high);
    let mut low_parts = low_parts; let mut high_parts = high_parts;
    let mut low_sign_prefix: Vec<(String, String)> = Vec::new();
    if config.sign_display != "auto" {
        while matches!(high_parts.first().map(|(kind, _)| kind.as_str()), Some("plusSign" | "minusSign")) { high_parts.remove(0); }
        while matches!(low_parts.first().map(|(kind, _)| kind.as_str()), Some("plusSign" | "minusSign")) { low_sign_prefix.push(low_parts.remove(0)); }
    }
    let suffix_len = common_suffix_len(&low_parts, &high_parts);
    let shared_suffix = if suffix_len > 0 { let start = low_parts.len() - suffix_len; let suffix = low_parts[start..].to_vec(); low_parts.truncate(start); high_parts.truncate(high_parts.len() - suffix_len); suffix } else { Vec::new() };
    let prefix_len = if config.sign_display != "auto" { common_prefix_len(&low_parts, &high_parts) } else { 0 };
    let mut shared_prefix = low_sign_prefix; if prefix_len > 0 { shared_prefix.extend(low_parts[..prefix_len].iter().cloned()); }
    if prefix_len > 0 { low_parts.drain(..prefix_len); high_parts.drain(..prefix_len); }
    let separator = if config.sign_display != "auto" && prefix_len > 0 && shared_suffix.is_empty() { "–" } else { parity_separator(&config) };
    let mut out = shared_prefix; out.extend(low_parts); out.push(("literal".to_owned(), separator.to_owned())); out.extend(high_parts); out.extend(shared_suffix);
    Ok(sval(vm, &concat_parts(&out)))
}
fn common_prefix_len(a: &[(String, String)], b: &[(String, String)]) -> usize {
    let mut len = 0; while len < a.len() && len < b.len() && a[len] == b[len] { len += 1; } len
}
fn common_suffix_len(a: &[(String, String)], b: &[(String, String)]) -> usize {
    let mut len = 0; while len < a.len() && len < b.len() && a[a.len() - 1 - len] == b[b.len() - 1 - len] { len += 1; } len
}
fn concat_parts(parts: &[(String, String)]) -> String { parts.iter().map(|(_, text)| text.as_str()).collect() }
fn format_range_to_parts(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRangeToParts requires two values")) }
    let start = parse_math_value(vm, start_value)?; let end = parse_math_value(vm, end_value)?;
    if matches!(start.special, Some(Special::Nan)) || matches!(end.special, Some(Special::Nan)) { return Err(err(ErrorKind::RangeError, "formatRangeToParts cannot format NaN")) }
    let start_parts = format_parsed_parts(&config, &start); let end_parts = format_parsed_parts(&config, &end);
    if start_parts == end_parts {
        let mut sourced: Vec<(String, String, &'static str)> = vec![("approximatelySign".to_owned(), "~".to_owned(), "shared")];
        for (kind, text) in start_parts { sourced.push((kind, text, "shared")); }
        return sourced_parts_to_array(vm, sourced);
    }
    let (low, high, low_parts, high_parts) = if start.approx <= end.approx { (&start, &end, start_parts, end_parts) } else { (&end, &start, end_parts, start_parts) };
    let _ = (low, high);
    let mut low_parts = low_parts; let mut high_parts = high_parts;
    let mut low_sign_prefix: Vec<(String, String)> = Vec::new();
    if config.sign_display != "auto" {
        while matches!(high_parts.first().map(|(kind, _)| kind.as_str()), Some("plusSign" | "minusSign")) { high_parts.remove(0); }
        while matches!(low_parts.first().map(|(kind, _)| kind.as_str()), Some("plusSign" | "minusSign")) { low_sign_prefix.push(low_parts.remove(0)); }
    }
    let suffix_len = common_suffix_len(&low_parts, &high_parts);
    let shared_suffix = if suffix_len > 0 { let start = low_parts.len() - suffix_len; let suffix = low_parts[start..].to_vec(); low_parts.truncate(start); high_parts.truncate(high_parts.len() - suffix_len); suffix } else { Vec::new() };
    let prefix_len = if config.sign_display != "auto" { common_prefix_len(&low_parts, &high_parts) } else { 0 };
    let mut shared_prefix = low_sign_prefix; if prefix_len > 0 { shared_prefix.extend(low_parts[..prefix_len].iter().cloned()); }
    if prefix_len > 0 { low_parts.drain(..prefix_len); high_parts.drain(..prefix_len); }
    let separator = if config.sign_display != "auto" && prefix_len > 0 && shared_suffix.is_empty() { "–" } else { parity_separator(&config) };
    let mut sourced: Vec<(String, String, &'static str)> = Vec::new();
    for (kind, text) in shared_prefix { sourced.push((kind, text, "shared")); }
    for (kind, text) in low_parts { sourced.push((kind, text, "startRange")); }
    sourced.push(("literal".to_owned(), separator.to_owned(), "shared"));
    for (kind, text) in high_parts { sourced.push((kind, text, "endRange")); }
    for (kind, text) in shared_suffix { sourced.push((kind, text, "shared")); }
    sourced_parts_to_array(vm, sourced)
}
fn sourced_parts_to_array(vm: &mut Vm, parts: Vec<(String, String, &'static str)>) -> R<Value> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, source) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let kind_value = sval(vm, &kind); vm.root_temp(kind_value); super::set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text); vm.root_temp(text_value); super::set_data_prop(vm, object, "value", text_value)?;
            let source_value = sval(vm, source); vm.root_temp(source_value); super::set_data_prop(vm, object, "source", source_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn supported_locales_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let supported: Vec<String> = requested.into_iter().filter(|tag| tag.split('-').next() != Some("zxx")).collect();
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(supported.len());
        for tag in supported { let value = sval(vm, &tag); vm.root_temp(value); values.push(value); }
        make_array_owned(vm, values)
    })
}
pub(super) fn install(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); let proto_value = Value::from_object(proto); vm.root_temp(proto_value);
    let ctor = install_constructor(vm, intl, "NumberFormat", number_format_ctor, proto, 0);
    super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "resolvedOptions", resolved_options, 0);
    add_method(vm, pv, "formatToParts", format_to_parts, 1);
    add_method(vm, pv, "formatRange", format_range, 2);
    add_method(vm, pv, "formatRangeToParts", format_range_to_parts, 2);
    crate::builtins::object::add_accessor(vm, proto_value, "format", Some(format_getter), None);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of, 1);
    super::define_to_string_tag(vm, proto, "Intl.NumberFormat");
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String { eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")) }
    #[test]
    fn number_format_basics() {
        assert_eq!(eval("new Intl.NumberFormat('en-US').format(1234567.89)"), "1,234,567.89");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{useGrouping:false}).format(1000)"), "1000");
        assert_eq!(eval("new Intl.NumberFormat('de-DE').format(1234.5)"), "1.234,5");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{style:'percent'}).format(0.25)"), "25%");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{style:'currency',currency:'USD'}).format(12.5)"), "$12.50");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{style:'unit',unit:'kilometer-per-hour'}).format(5)"), "5 km/h");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{minimumFractionDigits:2}).format(1.5)"), "1.50");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{minimumSignificantDigits:3,maximumSignificantDigits:5}).format(1.5)"), "1.50");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{notation:'compact'}).format(9876)"), "9.9K");
        assert_eq!(eval("new Intl.NumberFormat('en-US').resolvedOptions().style"), "decimal");
        assert_eq!(eval("new Intl.NumberFormat('en-US').resolvedOptions().minimumFractionDigits"), "0");
        assert_eq!(eval("new Intl.NumberFormat('en-US').resolvedOptions().maximumFractionDigits"), "3");
        assert_eq!(eval("Intl.NumberFormat.supportedLocalesOf(['en-US','zxx']).join(',')"), "en-US");
        assert_eq!(eval("(function(){ try { new Intl.NumberFormat('en',{currency:'US'}); return 'no'; } catch(e) { return e.name; } })()"), "RangeError");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{maximumFractionDigits:20}).format('987654321987654321')"), "987,654,321,987,654,321");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{roundingIncrement:2,minimumFractionDigits:1,maximumFractionDigits:1}).format(1.25)"), "1.2");
        assert_eq!(eval("new Intl.NumberFormat('en-US',{roundingMode:'ceil',maximumSignificantDigits:2}).format(-1.15)"), "-1.1");
    }
}
