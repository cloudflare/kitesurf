// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.NumberFormat`, `format`, `formatToParts`, and `formatRange`.

use super::{BRAND_NUMBER_FORMAT, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, alloc_intl_instance, brand_state, canonicalize_locale_list, canonicalize_tag, get_option_enum, get_option_number, get_option_string, install_constructor, join_fields, make_array_owned, make_bound_function, new_object, object_proto, option_get, options_object, proto_for_call, sorted_list, split_fields, to_bool, to_text};
use crate::builtins::number_ops::number_to_string;
use crate::builtins::{FALSE, R, arg, err, sval, to_num, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

const DIGITS: &str = "adlm=𞥐𞥑𞥒𞥓𞥔𞥕𞥖𞥗𞥘𞥙 ahom=𑜰𑜱𑜲𑜳𑜴𑜵𑜶𑜷𑜸𑜹 arab=٠١٢٣٤٥٦٧٨٩ arabext=۰۱۲۳۴۵۶۷۸۹ bali=᭐᭑᭒᭓᭔᭕᭖᭗᭘᭙ beng=০১২৩৪৫৬৭৮৯ deva=०१२३४५६७८९ fullwide=０１２３４５６７８９ gujr=૦૧૨૩૪૫૬૭૮૯ guru=੦੧੨੩੪੫੬੭੮੯ hanidec=〇一二三四五六七八九 khmr=០១២៣៤៥៦៧៨៩ knda=೦೧೨೩೪೫೬೭೮೯ laoo=໐໑໒໓໔໕໖໗໘໙ latn=0123456789 mlym=൦൧൨൩൪൫൬൭൮൯ mymr=၀၁၂၃၄၅၆၇၈၉ orya=୦୧୨୩୪୫୬୭୮୯ tamldec=௦௧௨௩௪௫௬௭௮௯ telu=౦౧౨౩౪౫౬౭౮౯ thai=๐๑๒๓๔๕๖๗๘๙ tibt=༠༡༢༣༤༥༦༧༨༩";

fn digit_map(system: &str) -> Vec<char> {
    let prefix = format!("{system}=");
    for entry in DIGITS.split_ascii_whitespace() {
        if let Some(rest) = entry.strip_prefix(&prefix) && rest.chars().count() == 10 { return rest.chars().collect() }
    }
    "0123456789".chars().collect()
}

fn localize_digits(text: &str, map: &[char]) -> String {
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
    let use_grouping_value = option_get(vm, host, options, "useGrouping")?;
    let use_grouping = if use_grouping_value.is_undefined() { "auto".to_owned() }
        else if use_grouping_value.is_string() || use_grouping_value.is_object() {
            let text = to_text(vm, use_grouping_value)?;
            match text.as_str() { "min2" | "auto" | "always" | "false" => text, _ => return Err(err(ErrorKind::RangeError, "invalid useGrouping")) }
        } else { let flag = to_bool(vm, use_grouping_value); if flag { "always" } else { "false" }.to_owned() };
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
    let base_locale = super::resolved_locale_id(&parsed);
    let mut resolved_locale = base_locale.to_string();
    if let Some(nu) = parsed.keyword("nu") && (!is_supported_numbering_system(&nu) || nu != numbering_system) {
        let mut loc = base_locale.clone(); loc.remove_keyword("nu");
        if nu == numbering_system { loc.set_keyword("nu", nu); }
        resolved_locale = loc.to_string();
    }
    let config = Config { locale: resolved_locale, numbering_system, style, currency, currency_display, currency_sign, unit, unit_display, min_int, min_frac, max_frac, min_sig, max_sig, use_grouping, notation, compact_display, sign_display, rounding_increment, rounding_mode, rounding_priority, trailing_zero };
    let proto = proto_for_call(vm, this, number_format_ctor, "NumberFormat")?;
    alloc_intl_instance(vm, proto, BRAND_NUMBER_FORMAT, &config.encode())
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

fn format_parts(vm: &mut Vm, config: &Config, value: Value) -> R<(Vec<(String, String)>, f64)> {
    let number = to_num(vm, value)?;
    let negative = number.is_sign_negative() && !number.is_nan();
    let negative_zero = number == 0.0 && negative; let abs = number.abs();
    let is_nan = number.is_nan(); let is_inf = number.is_infinite();
    let sign_kind = if is_nan { if config.sign_display == "always" { Some("plusSign") } else { None } }
        else if abs == 0.0 {
            match config.sign_display.as_str() {
                "always" => Some(if negative { "minusSign" } else { "plusSign" }),
                "exceptZero" | "never" => None,
                _ => if negative_zero { Some("minusSign") } else { None },
            }
        } else if negative { if config.sign_display == "never" { None } else { Some("minusSign") } }
        else { match config.sign_display.as_str() { "always" | "exceptZero" | "negative" => Some("plusSign"), _ => None } };
    let mut parts: Vec<(String, String)> = Vec::new();
    if let Some(kind) = sign_kind { parts.push((kind.to_owned(), if kind == "minusSign" { "-" } else { "+" }.to_owned())); }
    if is_nan || is_inf {
        let map = digit_map(&config.numbering_system);
        let (kind, text) = if is_nan { ("nan", "NaN".to_owned()) } else { ("infinity", localize_digits("∞", &map)) };
        parts.push((kind.to_owned(), text));
        if config.style == "percent" { parts.push(("percentSign".to_owned(), "%".to_owned())); }
        return Ok((parts, number));
    }
    let negative_magnitude = negative; let mut working = abs; let mut suffix: Vec<(String, String)> = Vec::new();
    if config.style == "percent" { working *= 100.0; suffix.push(("percentSign".to_owned(), "%".to_owned())); }
    let mut prefix: Vec<(String, String)> = Vec::new(); let mut number_config = config.clone();
    if config.style == "currency" {
        let (symbol, is_code) = currency_display_text(config);
        if config.currency_sign == "accounting" && negative_magnitude && sign_kind.is_some() {
            parts.clear(); prefix.push(("literal".to_owned(), "(".to_owned())); suffix.push(("literal".to_owned(), ")".to_owned()));
        }
        let language = config.locale.split('-').next().unwrap_or("en");
        let western_prefix = matches!(language, "en" | "zh" | "ja" | "ko");
        if is_code || (western_prefix && symbol != config.currency) {
            prefix.push(("currency".to_owned(), symbol.clone()));
            if is_code && !symbol.is_empty() { prefix.push(("literal".to_owned(), " ".to_owned())); }
        } else {
            suffix.insert(0, ("currency".to_owned(), symbol));
            if !western_prefix { suffix.insert(0, ("literal".to_owned(), "\u{a0}".to_owned())); }
        }
    }
    let mut notation_parts: Vec<(String, String)> = Vec::new();
    if config.notation == "compact" && working >= 1000.0 {
        let exponent = ((working.log10() / 3.0).floor() as i32 * 3).clamp(3, 12);
        working /= 10f64.powi(exponent);
        let short = match exponent { 3 => "K", 6 => "M", 9 => "B", _ => "T" };
        let long = match exponent { 3 => "thousand", 6 => "million", 9 => "billion", _ => "trillion" };
        if config.compact_display == "long" { suffix.push(("compact".to_owned(), format!(" {long}"))); }
        else { suffix.push(("compact".to_owned(), short.to_owned())); }
        let max_frac = compact_max_frac(working); number_config.min_frac = 0; number_config.max_frac = max_frac; number_config.min_sig = 0; number_config.max_sig = 0;
    } else if config.notation == "scientific" || config.notation == "engineering" {
        let exponent = if working == 0.0 { 0 }
            else if config.notation == "engineering" { (working.log10() / 3.0).floor() as i32 * 3 }
            else { working.log10().floor() as i32 };
        working = if working == 0.0 { 0.0 } else { working / 10f64.powi(exponent) };
        if number_config.min_sig == 0 && number_config.max_sig == 0 { number_config.min_frac = 0; number_config.max_frac = 3; }
        notation_parts.push(("exponentSeparator".to_owned(), "E".to_owned()));
        if exponent < 0 { notation_parts.push(("exponentMinusSign".to_owned(), "-".to_owned())); }
        notation_parts.push(("exponentInteger".to_owned(), exponent.abs().to_string()));
    }
    if config.style == "unit" {
        let (unit_text, space) = unit_display_text(config);
        if space { suffix.push(("literal".to_owned(), " ".to_owned())); }
        suffix.push(("unit".to_owned(), unit_text));
    }
    if config.notation == "compact" && working < 1000.0 {
        let max_frac = compact_max_frac(working); number_config.min_frac = 0; number_config.max_frac = max_frac; number_config.min_sig = 0; number_config.max_sig = 0;
    }
    let number_parts = format_number_parts(&number_config, working)?;
    parts.extend(prefix); parts.extend(number_parts); parts.extend(notation_parts); parts.extend(suffix);
    Ok((parts, number))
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
    let symbol = match config.currency.as_str() { "USD" => "$", "EUR" => "€", "GBP" => "£", "JPY" => "¥", "CNY" => "CN¥", "INR" => "₹", "KRW" => "₩", "AUD" => "A$", "CAD" => "CA$", "CHF" => "CHF", "XTS" => "XTS", _ => return (config.currency.clone(), true) };
    (symbol.to_owned(), false)
}
fn unit_display_text(config: &Config) -> (String, bool) {
    let plural = |name: &str| -> String { match name { "kilometer" => "kilometers".to_owned(), "meter" => "meters".to_owned(), "hour" => "hours".to_owned(), "second" => "seconds".to_owned(), "minute" => "minutes".to_owned(), "day" => "days".to_owned(), "percent" => "percent".to_owned(), other => other.to_owned() } };
    let short = |unit: &str| -> String { match unit { "kilometer" => "km", "meter" => "m", "hour" => "h", "second" => "s", "minute" => "min", "day" => "d", "percent" => "%", "liter" => "L", "gram" => "g", "kilogram" => "kg", "celsius" => "°C", "fahrenheit" => "°F", "mile" => "mi", "foot" => "ft", "inch" => "in", "yard" => "yd", "pound" => "lb", "ounce" => "oz", other => other }.to_owned() };
    let unit = config.unit.as_str();
    let text = if let Some((left, right)) = unit.split_once("-per-") {
        match config.unit_display.as_str() { "long" => format!("{} per {}", plural(left), plural(right)), _ => format!("{}/{}", short(left), short(right)) }
    } else { match config.unit_display.as_str() { "long" => plural(unit), _ => short(unit) } };
    (text, config.unit_display != "narrow")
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
fn locale_separators(locale: &str) -> (String, String, bool) {
    let parsed = canonicalize_tag(locale);
    let language = parsed.as_ref().map(|l| l.language.as_str()).unwrap_or("en");
    let region = parsed.as_ref().and_then(|l| l.region.clone()).unwrap_or_default();
    let (decimal, group) = match language {
        "de" | "fr" | "es" | "it" | "pt" | "nl" | "pl" | "cs" | "sk" | "hu" | "ro" | "id" | "vi" | "tr" | "da" | "fi" | "no" | "nb" | "nn" | "sv" | "is" | "hr" | "sr" | "sl" => (",", "."),
        "ar" | "fa" | "ur" | "ps" => ("\u{66b}", "\u{66c}"), _ => (".", ","),
    };
    (decimal.to_owned(), group.to_owned(), language == "en" && region == "IN")
}
fn format_number_parts(config: &Config, value: f64) -> R<Vec<(String, String)>> {
    let (decimal_sep, group_sep, indian) = locale_separators(&config.locale);
    let map = digit_map(&config.numbering_system);
    let mut dec = parse_decimal_text(&number_to_string(value, 10)).ok_or_else(|| err(ErrorKind::InternalError, "cannot format number"))?;
    if value == 0.0 { dec = Decimal { digits: vec![0], point: 1 }; }
    let uses_sig = config.max_sig > 0;
    let uses_frac = config.min_frac > 0 || config.max_frac > 0 || config.rounding_priority != "auto";
    let mut keep_sig: Option<i32> = None; let mut keep_frac: Option<i32> = None;
    if uses_sig { keep_sig = Some(config.max_sig as i32); }
    if uses_frac || !uses_sig { keep_frac = Some(dec.point + config.max_frac as i32); }
    let keep = match (keep_sig, keep_frac) {
        (Some(sig), Some(frac)) => match config.rounding_priority.as_str() { "morePrecision" => Some(sig.max(frac)), "lessPrecision" => Some(sig.min(frac)), _ => Some(sig) },
        (Some(sig), None) => Some(sig), (None, Some(frac)) => Some(frac), (None, None) => None,
    };
    if let Some(keep) = keep {
        let mut trial = dec.clone();
        round_decimal(&mut trial, keep, &config.rounding_mode, true);
        if config.rounding_increment > 1 && config.max_sig == 0 { quantize_increment(&mut trial, config.rounding_increment, config.max_frac); }
        dec = trial;
    }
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
    while frac_digits.len() < config.min_frac as usize { frac_digits.push('0'); }
    if config.trailing_zero == "stripIfInteger" && frac_digits.chars().all(|c| c == '0') { frac_digits.clear(); }
    if uses_sig {
        let mut sig_count = 0usize; let mut seen = false;
        for ch in int_digits.chars() { seen = seen || ch != '0'; if seen { sig_count += 1; } }
        if !seen { sig_count = 1; }
        for ch in frac_digits.chars() { seen = seen || ch != '0'; if seen { sig_count += 1; } }
        while sig_count < config.min_sig as usize { frac_digits.push('0'); sig_count += 1; }
        if frac_digits.is_empty() && int_digits == "0" && config.min_sig > 1 { for _ in 1..config.min_sig { frac_digits.push('0'); } }
        if frac_digits.len() > config.max_frac as usize && config.max_frac > 0 && config.rounding_priority != "auto" { frac_digits.truncate(config.max_frac as usize); }
    }
    let localize = |text: &str| localize_digits(text, &map);
    let mut parts: Vec<(String, String)> = Vec::new();
    let grouping = match config.use_grouping.as_str() { "false" => false, "always" => int_digits.len() > 3, "min2" => int_digits.len() > 4, _ => int_digits.len() > 3 };
    let groups: Vec<&str> = if grouping { split_groups(&int_digits, indian) } else { vec![int_digits.as_str()] };
    for (index, group) in groups.iter().enumerate() {
        if index > 0 { parts.push(("group".to_owned(), group_sep.clone())); }
        parts.push(("integer".to_owned(), localize(group)));
    }
    if !frac_digits.is_empty() { parts.push(("decimal".to_owned(), decimal_sep)); parts.push(("fraction".to_owned(), localize(&frac_digits))); }
    Ok(parts)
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
fn quantize_increment(dec: &mut Decimal, increment: u32, max_frac: u32) {
    let scale = 10i64.pow(max_frac.min(9)); let value = decimal_to_f64(dec);
    let step = f64::from(increment) / scale as f64;
    if step <= 0.0 { return }
    let rounded = (value / step).round() * step;
    if let Some(parsed) = parse_decimal_text(&number_to_string(rounded, 10)) { dec.digits = parsed.digits; dec.point = parsed.point; }
}
fn decimal_to_f64(dec: &Decimal) -> f64 {
    let mut out = 0.0;
    for (index, digit) in dec.digits.iter().enumerate() { out += f64::from(*digit) * 10f64.powi(dec.point - 1 - index as i32); }
    out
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
fn format_range(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRange requires two values")) }
    let start = to_num(vm, start_value)?; let end = to_num(vm, end_value)?;
    if start.is_nan() || end.is_nan() { return Err(err(ErrorKind::RangeError, "formatRange cannot format NaN")) }
    if start == end { let (parts, _) = format_parts(vm, &config, start_value)?; return Ok(sval(vm, &concat_parts(&parts))) }
    let (low, high) = if start <= end { (start_value, end_value) } else { (end_value, start_value) };
    let (start_parts, _) = format_parts(vm, &config, low)?; let (end_parts, _) = format_parts(vm, &config, high)?;
    Ok(sval(vm, &format!("{} – {}", concat_parts(&start_parts), concat_parts(&end_parts))))
}
fn concat_parts(parts: &[(String, String)]) -> String { parts.iter().map(|(_, text)| text.as_str()).collect() }
fn format_range_to_parts(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_NUMBER_FORMAT)?; let config = Config::decode(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "formatRangeToParts requires two values")) }
    let start = to_num(vm, start_value)?; let end = to_num(vm, end_value)?;
    if start.is_nan() || end.is_nan() { return Err(err(ErrorKind::RangeError, "formatRangeToParts cannot format NaN")) }
    let (start_value, end_value) = if start <= end { (start_value, end_value) } else { (end_value, start_value) };
    let mut parts = format_parts(vm, &config, start_value)?.0;
    parts.push(("literal".to_owned(), " – ".to_owned()));
    parts.extend(format_parts(vm, &config, end_value)?.0);
    parts_to_array(vm, parts)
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
    }
}
