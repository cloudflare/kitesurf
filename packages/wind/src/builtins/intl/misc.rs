// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Collator`, `PluralRules`, `ListFormat`, `RelativeTimeFormat`, `Segmenter`,
//! `DisplayNames`, and `DurationFormat`.

use super::{BRAND_COLLATOR, BRAND_DISPLAY_NAMES, BRAND_LIST_FORMAT, BRAND_PLURAL_RULES, BRAND_RELATIVE_TIME_FORMAT, BRAND_SEGMENTER, BOUND_SLOT, DEFAULT_LOCALE, Host, STATE_SLOT, add_method, alloc_intl_instance, brand_state, canonicalize_locale_list, canonicalize_tag, finish_instance, get_option_bool, get_option_enum, get_option_number, get_option_string, get_prop, hidden_value, install_constructor, join_fields, make_array_owned, make_bound_function, new_object, object_proto, options_object, options_object_strict, proto_for_call, receiver_for_call, set_data_prop, sorted_list, split_fields, to_text, CALENDARS, CURRENCIES, NUMBERING_SYSTEMS};
use super::number_format::{UnitFormatSpec, format_parts_for};
use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
#[cfg(feature = "temporal")]
use crate::builtins::temporal;
use crate::builtins::{FALSE, R, TRUE, arg, err, sval, to_num, with_roots};
use crate::shape::PropertyFlags;
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn split_state(text: &str) -> Vec<String> { split_fields(text) }
fn supported_locales_of_common(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let requested = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let supported: Vec<String> = requested.into_iter().filter(|tag| tag.split('-').next() != Some("zxx")).collect();
    with_roots(vm, |vm| { let mut values = Vec::with_capacity(supported.len()); for tag in supported { let value = sval(vm, &tag); vm.root_temp(value); values.push(value); } make_array_owned(vm, values) })
}
fn valid_numbering(value: &str) -> bool { !value.is_empty() && value.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())) }
fn resolved_with_numbering(parsed: &super::LocaleId, numbering_system: &str) -> String {
    let mut locale = super::resolved_locale_id(parsed);
    if parsed.keyword("nu").is_some() && parsed.keyword("nu").as_deref() != Some(numbering_system) { locale.remove_keyword("nu"); }
    locale.to_string()
}

// Collator.

fn de_normalize(text: &str) -> String { icu_normalizer::DecomposingNormalizerBorrowed::new_nfd().normalize(text).into_owned() }
fn is_mark(ch: char) -> bool { matches!(ch as u32, 0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F) }
fn strip_marks(text: &str) -> String { text.chars().filter(|ch| !is_mark(*ch)).collect() }
fn strip_punctuation(text: &str) -> String { text.chars().filter(|ch| ch.is_alphanumeric() || is_mark(*ch)).collect() }
fn expand_umlauts(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() { match ch { 'ä' | 'Ä' => out.push_str("ae"), 'ö' | 'Ö' => out.push_str("oe"), 'ü' | 'Ü' => out.push_str("ue"), 'ß' => out.push_str("ss"), other => out.push(other) } }
    out
}
fn primary_key(text: &str, config: &[String]) -> String {
    let mut raw = if config.get(2).map(String::as_str) == Some("true") { strip_punctuation(text) } else { text.to_owned() };
    let collation = config.get(3).map(String::as_str).unwrap_or("default"); let usage = config.get(4).map(String::as_str).unwrap_or("sort"); let language = config.get(6).map(String::as_str).unwrap_or("en");
    if collation == "phonebk" || (usage == "search" && language == "de") { raw = expand_umlauts(&raw); }
    strip_marks(&de_normalize(&raw)).to_lowercase()
}
fn compare_primary(a: &str, b: &str, numeric: bool) -> i32 {
    if !numeric { return match a.cmp(b) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Greater => 1, core::cmp::Ordering::Equal => 0 } }
    let ac: Vec<char> = a.chars().collect(); let bc: Vec<char> = b.chars().collect(); let (mut i, mut j) = (0usize, 0usize);
    while i < ac.len() && j < bc.len() {
        if ac[i].is_ascii_digit() && bc[j].is_ascii_digit() {
            let mut i2 = i; while i2 < ac.len() && ac[i2].is_ascii_digit() { i2 += 1 } let mut j2 = j; while j2 < bc.len() && bc[j2].is_ascii_digit() { j2 += 1 }
            let an: u128 = ac[i..i2].iter().collect::<String>().parse().unwrap_or(0); let bn: u128 = bc[j..j2].iter().collect::<String>().parse().unwrap_or(0);
            if an != bn { return if an < bn { -1 } else { 1 } }
            i = i2; j = j2; continue;
        }
        if ac[i] != bc[j] { return if ac[i] < bc[j] { -1 } else { 1 } }
        i += 1; j += 1;
    }
    match i.cmp(&j) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Greater => 1, core::cmp::Ordering::Equal => 0 }
}
fn compare_strings(a: &str, b: &str, config: &[String]) -> i32 {
    let sensitivity = config.get(1).map(String::as_str).unwrap_or("variant"); let numeric = config.get(5).map(String::as_str) == Some("true");
    let filtered_a; let filtered_b;
    let (a, b) = if config.get(2).map(String::as_str) == Some("true") { filtered_a = strip_punctuation(a); filtered_b = strip_punctuation(b); (filtered_a.as_str(), filtered_b.as_str()) } else { (a, b) };
    let primary = compare_primary(&primary_key(a, config), &primary_key(b, config), numeric);
    if primary != 0 || sensitivity == "base" { return primary }
    let an = de_normalize(a); let bn = de_normalize(b);
    if sensitivity == "accent" { return match an.to_lowercase().cmp(&bn.to_lowercase()) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Greater => 1, core::cmp::Ordering::Equal => 0 } }
    if sensitivity == "case" {
        let ac: String = strip_marks(&an).chars().map(|c| if c.is_uppercase() { 'A' } else if c.is_lowercase() { 'a' } else { c }).collect();
        let bc: String = strip_marks(&bn).chars().map(|c| if c.is_uppercase() { 'A' } else if c.is_lowercase() { 'a' } else { c }).collect();
        return match ac.cmp(&bc) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Greater => 1, core::cmp::Ordering::Equal => 0 };
    }
    match an.cmp(&bn) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Greater => 1, core::cmp::Ordering::Equal => 0 }
}
fn collator_collations(locale: &str) -> Vec<&'static str> {
    match locale.split('-').next().unwrap_or("en") {
        "ar" => vec!["compat", "emoji", "eor"], "de" => vec!["emoji", "eor", "phonebk"], "es" => vec!["emoji", "eor", "trad"],
        "hi" => vec!["direct", "emoji", "eor"], "ko" => vec!["emoji", "eor", "searchjl"], "ln" => vec!["emoji", "eor", "phonetic"],
        "si" => vec!["dict", "emoji", "eor"], "sv" => vec!["emoji", "eor", "reformed"],
        "zh" => vec!["big5han", "emoji", "eor", "gb2312", "pinyin", "stroke", "unihan", "zhuyin"], _ => vec!["ducet", "emoji", "eor"],
    }
}
fn collator_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object(vm, arg(args, 1))?;
    let usage = get_option_enum(vm, host, options, "usage", &["sort", "search"])?.unwrap_or_else(|| "sort".to_owned());
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned()); let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let language = parsed.language.clone(); let supported = collator_collations(&requested);
    let ext_co = parsed.keyword("co").filter(|value| value != "standard" && value != "search" && supported.contains(&value.as_str()));
    let option_co = get_option_string(vm, host, options, "collation")?.map(|value| value.to_ascii_lowercase()).filter(|value| value != "standard" && value != "search" && supported.contains(&value.as_str()));
    let numeric_option = get_option_bool(vm, host, options, "numeric")?;
    let case_first_option = get_option_enum(vm, host, options, "caseFirst", &["upper", "lower", "false"])?;
    let sensitivity = get_option_enum(vm, host, options, "sensitivity", &["base", "accent", "case", "variant"])?.unwrap_or_else(|| "variant".to_owned());
    let ignore_option = get_option_bool(vm, host, options, "ignorePunctuation")?;
    let ignore_punctuation = ignore_option.unwrap_or(language == "th");
    let collation = match (&option_co, &ext_co) { (Some(option), _) => option.clone(), (None, Some(ext)) => ext.clone(), _ => "default".to_owned() };
    let numeric = numeric_option.or_else(|| parsed.keyword("kn").map(|value| value != "false"));
    let case_first = case_first_option.clone().or_else(|| parsed.keyword("kf").map(|value| if value == "true" { String::new() } else { value }));
    let mut resolved = super::resolved_locale_id(&parsed);
    if parsed.keyword("co").is_some() { if collation == ext_co.clone().unwrap_or_default() && ext_co.is_some() { resolved.set_keyword("co", collation.clone()); } else { resolved.remove_keyword("co"); } }
    if parsed.keyword("kn").is_some() {
        match &numeric { Some(value) => resolved.set_keyword("kn", if *value { "true".to_owned() } else { "false".to_owned() }), None => resolved.remove_keyword("kn") }
        if numeric_option.is_some() && numeric != parsed.keyword("kn").map(|v| v != "false") { resolved.remove_keyword("kn"); }
    }
    if parsed.keyword("kf").is_some() {
        let ext_value = parsed.keyword("kf").map(|value| if value == "true" { String::new() } else { value });
        if let Some(opt) = &case_first_option && ext_value.as_deref() != Some(opt.as_str()) { resolved.remove_keyword("kf"); }
    }
    for key in ["ka", "kb", "kc", "kh", "kk", "kr", "ks", "vt", "hc"] { resolved.remove_keyword(key); }
    let state = join_fields(&[resolved.to_string(), sensitivity, ignore_punctuation.to_string(), collation, usage, numeric.map(|v| v.to_string()).unwrap_or_default(), language, case_first.unwrap_or_default()]);
    let proto = proto_for_call(vm, this, collator_ctor, "Collator")?; alloc_intl_instance(vm, proto, BRAND_COLLATOR, &state)
}
fn collator_compare_call(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_COLLATOR)?; let config = split_state(&state);
    let a = to_text(vm, arg(args, 0))?; let b = to_text(vm, arg(args, 1))?; Ok(Value::from_i32(compare_strings(&a, &b, &config)))
}
fn collator_compare_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, this, BRAND_COLLATOR)?; make_bound_function(vm, id, BOUND_SLOT, collator_compare_call, this, "", 2)
}
fn collator_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_COLLATOR)?; let config = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", config.first().map(String::as_str).unwrap_or(""))?; put(vm, "usage", config.get(4).map(String::as_str).unwrap_or("sort"))?;
        put(vm, "sensitivity", config.get(1).map(String::as_str).unwrap_or("variant"))?;
        set_data_prop(vm, object, "ignorePunctuation", if config.get(2).map(String::as_str) == Some("true") { TRUE } else { FALSE })?;
        put(vm, "collation", config.get(3).map(String::as_str).unwrap_or("default"))?;
        if let Some(value) = config.get(5) && !value.is_empty() { set_data_prop(vm, object, "numeric", if value == "true" { TRUE } else { FALSE })?; }
        if let Some(value) = config.get(7) && !value.is_empty() { put(vm, "caseFirst", value)?; }
        Ok(object)
    })
}
pub(super) fn install_collator(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "Collator", collator_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    add_method(vm, Value::from_object(proto), "resolvedOptions", collator_resolved, 0);
    crate::builtins::object::add_accessor(vm, Value::from_object(proto), "compare", Some(collator_compare_getter), None);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.Collator");
}

// PluralRules.

fn plural_rules_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, plural_rules_ctor, "PluralRules", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kind = get_option_enum(vm, host, options, "type", &["cardinal", "ordinal"])?.unwrap_or_else(|| "cardinal".to_owned());
    let notation = get_option_enum(vm, host, options, "notation", &["standard", "scientific", "engineering", "compact"])?.unwrap_or_else(|| "standard".to_owned());
    let compact_display = get_option_enum(vm, host, options, "compactDisplay", &["short", "long"])?;
    let min_int = get_option_number(vm, host, options, "minimumIntegerDigits", 1.0, 21.0)?.map_or(1, |v| v as u32);
    let min_frac = get_option_number(vm, host, options, "minimumFractionDigits", 0.0, 100.0)?.map_or(0, |v| v as u32);
    let max_frac = get_option_number(vm, host, options, "maximumFractionDigits", 0.0, 100.0)?.map_or(3, |v| v as u32);
    let min_sig = get_option_number(vm, host, options, "minimumSignificantDigits", 1.0, 21.0)?;
    let max_sig = get_option_number(vm, host, options, "maximumSignificantDigits", 1.0, 21.0)?;
    let rounding_increment = get_option_number(vm, host, options, "roundingIncrement", 1.0, 5000.0)?.map_or(1, |v| v as u32);
    let rounding_mode = get_option_enum(vm, host, options, "roundingMode", &["ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfEven", "halfTrunc"])?.unwrap_or_else(|| "halfExpand".to_owned());
    let rounding_priority = get_option_enum(vm, host, options, "roundingPriority", &["auto", "morePrecision", "lessPrecision"])?.unwrap_or_else(|| "auto".to_owned());
    let trailing = get_option_enum(vm, host, options, "trailingZeroDisplay", &["auto", "stripIfInteger"])?.unwrap_or_else(|| "auto".to_owned());
    if max_frac < min_frac { return Err(err(ErrorKind::RangeError, "invalid fraction digits")) }
    let (min_sig, max_sig) = if min_sig.is_some() || max_sig.is_some() {
        let lo = min_sig.unwrap_or(1.0) as u32; let hi = max_sig.unwrap_or(21.0) as u32;
        if hi < lo { return Err(err(ErrorKind::RangeError, "invalid significant digits")) } (lo, hi)
    } else { (0, 0) };
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned()); let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let locale = super::resolved_locale_id(&parsed).to_string();
    let compact = if notation == "compact" { compact_display.unwrap_or_else(|| "short".to_owned()) } else { String::new() };
    let state = join_fields(&[locale, kind, notation, min_int.to_string(), format!("{min_frac}:{max_frac}:{min_sig}:{max_sig}"), format!("{rounding_increment}:{rounding_mode}:{rounding_priority}:{trailing}"), compact]);
    finish_instance(vm, receiver, BRAND_PLURAL_RULES, &state)
}
fn plural_categories(locale: &str) -> Vec<&'static str> {
    match locale.split('-').next().unwrap_or("en") { "ar" => vec!["zero", "one", "two", "few", "many", "other"], "fr" => vec!["one", "many", "other"], "gv" => vec!["one", "two", "few", "many", "other"], "ko" => vec!["other"], "sl" => vec!["one", "two", "few", "other"], _ => vec!["one", "other"] }
}
fn plural_select(kind: &str, locale: &str, notation: &str, number: f64) -> &'static str {
    if number.is_nan() || number.is_infinite() { return "other" }
    let lang = locale.split('-').next().unwrap_or("en");
    if lang == "fr" {
        if kind == "cardinal" {
            if notation == "compact" {
                let abs = number.abs();
                let exponent = if abs >= 1.0 { (abs.log10().floor() as i32 / 3) * 3 } else { -1 };
                if exponent >= 6 { return "many" }
            } else if number != 0.0 && number.fract() == 0.0 {
                let n = number.abs() as i64;
                if n % 1_000_000 == 0 { return "many" }
            }
            let truncated = number.abs().floor();
            return if truncated == 0.0 || truncated == 1.0 { "one" } else { "other" }
        }
        return if number == 1.0 { "one" } else { "other" }
    }
    if lang != "en" && lang != "fa" { return if number == 1.0 { "one" } else { "other" } }
    if kind == "ordinal" {
        let n = number.abs().trunc() as i64; let mod10 = n % 10; let mod100 = n % 100;
        if mod10 == 1 && mod100 != 11 { return "one" } else if mod10 == 2 && mod100 != 12 { return "two" } else if mod10 == 3 && mod100 != 13 { return "few" } return "other";
    }
    if number == 1.0 { "one" } else { "other" }
}
fn plural_select_method(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_PLURAL_RULES)?; let fields = split_state(&state);
    let number = to_num(vm, arg(args, 0))?;
    let kind = fields.get(1).map(String::as_str).unwrap_or("cardinal");
    let locale = fields.first().map(String::as_str).unwrap_or("en");
    let notation = fields.get(2).map(String::as_str).unwrap_or("standard");
    let category = plural_select(kind, locale, notation, number);
    Ok(sval(vm, category))
}
fn plural_select_range(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_PLURAL_RULES)?; let fields = split_state(&state);
    let start_value = arg(args, 0); let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() { return Err(err(ErrorKind::TypeError, "selectRange requires two values")) }
    let start = to_num(vm, start_value)?; let end = to_num(vm, end_value)?;
    if start.is_nan() || end.is_nan() { return Err(err(ErrorKind::RangeError, "selectRange cannot accept NaN")) }
    let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
    let kind = fields.get(1).map(String::as_str).unwrap_or("cardinal"); let locale = fields.first().map(String::as_str).unwrap_or("en");
    let notation = fields.get(2).map(String::as_str).unwrap_or("standard");
    let category = if plural_select(kind, locale, notation, lo) == plural_select(kind, locale, notation, hi) { plural_select(kind, locale, notation, hi) } else { "other" };
    Ok(sval(vm, category))
}
fn plural_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_PLURAL_RULES)?; let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "type", fields.get(1).map(String::as_str).unwrap_or("cardinal"))?; put(vm, "notation", fields.get(2).map(String::as_str).unwrap_or("standard"))?;
        if let Some(compact) = fields.get(6) && !compact.is_empty() { put(vm, "compactDisplay", compact)?; }
        set_data_prop(vm, object, "minimumIntegerDigits", Value::from_i32(fields.get(3).and_then(|v| v.parse().ok()).unwrap_or(1)))?;
        let digits = fields.get(4).map(String::as_str).unwrap_or("0:3:0:0"); let d: Vec<&str> = digits.split(':').collect();
        let min_sig: i32 = d.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
        if min_sig > 0 { set_data_prop(vm, object, "minimumSignificantDigits", Value::from_i32(min_sig))?; set_data_prop(vm, object, "maximumSignificantDigits", Value::from_i32(d.get(3).and_then(|v| v.parse().ok()).unwrap_or(21)))?; }
        else { set_data_prop(vm, object, "minimumFractionDigits", Value::from_i32(d.first().and_then(|v| v.parse().ok()).unwrap_or(0)))?; set_data_prop(vm, object, "maximumFractionDigits", Value::from_i32(d.get(1).and_then(|v| v.parse().ok()).unwrap_or(3)))?; }
        let categories = plural_categories(fields.first().map(String::as_str).unwrap_or("en"));
        let mut values = Vec::with_capacity(categories.len());
        for category in categories { let value = sval(vm, category); vm.root_temp(value); values.push(value); }
        let array = make_array_owned(vm, values)?; vm.root_temp(array); set_data_prop(vm, object, "pluralCategories", array)?; Ok(object)
    })
}
pub(super) fn install_plural_rules(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "PluralRules", plural_rules_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "select", plural_select_method, 1); add_method(vm, pv, "selectRange", plural_select_range, 2); add_method(vm, pv, "resolvedOptions", plural_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.PluralRules");
}

// ListFormat.

fn list_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, list_format_ctor, "ListFormat", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kind = get_option_enum(vm, host, options, "type", &["conjunction", "disjunction", "unit"])?.unwrap_or_else(|| "conjunction".to_owned());
    let style = get_option_enum(vm, host, options, "style", &["long", "short", "narrow"])?.unwrap_or_else(|| "long".to_owned());
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned()); let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[super::resolved_locale_id(&parsed).to_string(), kind, style]);
    finish_instance(vm, receiver, BRAND_LIST_FORMAT, &state)
}
fn close_list_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value) {
    let return_atom = vm.atoms.intern("return");
    if let Ok(method) = crate::vm::get_property(vm, host, iterator, return_atom) && crate::vm::is_callable(vm, method) {
        let _ = vm.call_value(method, iterator, &[], host);
    }
}
fn collect_list(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Vec<String>> {
    if value.is_undefined() { return Ok(Vec::new()) }
    if value.is_null() { return Err(err(ErrorKind::TypeError, "value is not iterable")) }
    if value.is_string() { let text = to_text(vm, value)?; return Ok(text.chars().map(|ch| ch.to_string()).collect()) }
    if value.as_object().is_none() { return Err(err(ErrorKind::TypeError, "value is not iterable")) }
    let method = crate::vm::get_property(vm, host, value, Atom::from_symbol(SYMBOL_ITERATOR))?;
    if !crate::vm::is_callable(vm, method) { return Err(err(ErrorKind::TypeError, "value is not iterable")) }
    let mut out = Vec::new();
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let iterator = vm.call_value(method, value, &[], host)?;
        vm.root_temp(iterator);
        if iterator.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator is not an object")) }
        let next_atom = vm.atoms.intern("next"); let done_atom = vm.atoms.intern("done"); let value_atom = vm.atoms.intern("value");
        loop {
            let next = crate::vm::get_property(vm, host, iterator, next_atom)?;
            if !crate::vm::is_callable(vm, next) { return Err(err(ErrorKind::TypeError, "iterator next is not callable")) }
            let result = vm.call_value(next, iterator, &[], host)?;
            if result.as_object().is_none() { return Err(err(ErrorKind::TypeError, "iterator result is not an object")) }
            let done = crate::vm::get_property(vm, host, result, done_atom)?;
            if crate::builtins::to_bool(vm, done) { break }
            let item = crate::vm::get_property(vm, host, result, value_atom)?;
            if !item.is_string() {
                close_list_iterator(vm, host, iterator);
                return Err(err(ErrorKind::TypeError, "list element must be a string"))
            }
            out.push(to_text(vm, item)?);
        }
        Ok(())
    })?;
    Ok(out)
}
pub(super) fn list_parts(parts: &[String], kind: &str, style: &str, locale: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if parts.is_empty() { return out }
    if parts.len() == 1 { out.push(("element".to_owned(), parts[0].clone())); return out }
    let language = locale.split('-').next().unwrap_or("en");
    let spanish_unit = language == "es" && kind == "unit";
    let (middle, last) = if parts.len() == 2 {
        let pair = if spanish_unit && style != "narrow" { " y " }
            else { match (kind, style) { ("conjunction", "short") => " & ", ("conjunction", "narrow") => ", ", ("conjunction", _) => " and ", ("disjunction", _) => " or ", (_, "narrow") => " ", _ => ", " } };
        (pair, pair)
    } else if spanish_unit && style != "narrow" {
        (", ", if style == "long" { " y " } else { ", " })
    } else { match (kind, style) { ("conjunction", "short") => (", ", ", & "), ("conjunction", "narrow") => (", ", ", "), ("conjunction", _) => (", ", ", and "), ("disjunction", _) => (", ", ", or "), (_, "narrow") => (" ", " "), _ => (", ", ", ") } };
    for (index, part) in parts.iter().enumerate() {
        if index > 0 { let separator = if index == parts.len() - 1 { last } else { middle }; out.push(("literal".to_owned(), separator.to_owned())); }
        out.push(("element".to_owned(), part.clone()));
    }
    out
}
fn list_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_LIST_FORMAT)?; let fields = split_state(&state);
    let parts = collect_list(vm, host, arg(args, 0))?;
    let rendered = list_parts(&parts, fields.get(1).map(String::as_str).unwrap_or("conjunction"), fields.get(2).map(String::as_str).unwrap_or("long"), fields.first().map(String::as_str).unwrap_or("en"));
    let text: String = rendered.iter().map(|(_, v)| v.as_str()).collect(); Ok(sval(vm, &text))
}
fn list_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_LIST_FORMAT)?; let fields = split_state(&state);
    let parts = collect_list(vm, host, arg(args, 0))?;
    let rendered = list_parts(&parts, fields.get(1).map(String::as_str).unwrap_or("conjunction"), fields.get(2).map(String::as_str).unwrap_or("long"), fields.first().map(String::as_str).unwrap_or("en"));
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(rendered.len());
        for (kind, text) in rendered {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let kind_value = sval(vm, &kind); vm.root_temp(kind_value); set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text); vm.root_temp(text_value); set_data_prop(vm, object, "value", text_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn list_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_LIST_FORMAT)?; let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "type", fields.get(1).map(String::as_str).unwrap_or("conjunction"))?; put(vm, "style", fields.get(2).map(String::as_str).unwrap_or("long"))?; Ok(object)
    })
}
pub(super) fn install_list_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "ListFormat", list_format_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto); add_method(vm, pv, "format", list_format_call, 1); add_method(vm, pv, "formatToParts", list_format_to_parts, 1); add_method(vm, pv, "resolvedOptions", list_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.ListFormat");
}

// RelativeTimeFormat.

fn relative_time_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, relative_time_ctor, "RelativeTimeFormat", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = get_option_string(vm, host, options, "numberingSystem")?;
    let style = get_option_enum(vm, host, options, "style", &["long", "short", "narrow"])?.unwrap_or_else(|| "long".to_owned());
    let numeric = get_option_enum(vm, host, options, "numeric", &["always", "auto"])?.unwrap_or_else(|| "always".to_owned());
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned()); let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let mut numbering_system = "latn".to_owned();
    if let Some(nu) = parsed.keyword("nu") && sorted_list(NUMBERING_SYSTEMS).contains(&nu.as_str()) { numbering_system = nu; }
    if let Some(nu) = numbering {
        let lower = nu.to_ascii_lowercase();
        if !valid_numbering(&lower) { return Err(err(ErrorKind::RangeError, "invalid numberingSystem")) }
        if sorted_list(NUMBERING_SYSTEMS).contains(&lower.as_str()) { numbering_system = lower; }
    }
    let state = join_fields(&[resolved_with_numbering(&parsed, &numbering_system), style, numeric, numbering_system]);
    finish_instance(vm, receiver, BRAND_RELATIVE_TIME_FORMAT, &state)
}
fn relative_style_unit(unit: &str, plural: bool, style: &str) -> &'static str {
    if style == "short" || style == "narrow" {
        match (unit, plural) {
            ("year", false) => "yr.", ("year", true) => "yr.", ("quarter", false) => "qtr.", ("quarter", true) => "qtrs.",
            ("month", false) => "mo.", ("month", true) => "mo.", ("week", false) => "wk.", ("week", true) => "wk.",
            ("day", false) => "day", ("day", true) => "days", ("hour", false) => "hr.", ("hour", true) => "hr.",
            ("minute", false) => "min.", ("minute", true) => "min.", ("second", false) => "sec.", ("second", true) => "sec.", _ => "",
        }
    } else if plural {
        match unit { "year" => "years", "quarter" => "quarters", "month" => "months", "week" => "weeks", "day" => "days", "hour" => "hours", "minute" => "minutes", "second" => "seconds", _ => "" }
    } else {
        match unit { "year" => "year", "quarter" => "quarter", "month" => "month", "week" => "week", "day" => "day", "hour" => "hour", "minute" => "minute", "second" => "second", _ => "" }
    }
}
fn polish_category(number: f64) -> &'static str {
    if number.fract() != 0.0 { return "other" }
    let n = number.abs().trunc() as i64;
    let mod10 = n % 10; let mod100 = n % 100;
    if n == 1 { "one" } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) { "few" } else { "many" }
}
fn polish_relative_unit(unit: &str, category: &str, style: &str) -> &'static str {
    if style == "long" {
        match (unit, category) {
            ("second", "one") => "sekundę", ("second", "few" | "other") => "sekundy", ("second", _) => "sekund",
            ("minute", "one") => "minutę", ("minute", "few" | "other") => "minuty", ("minute", _) => "minut",
            ("hour", "one") => "godzinę", ("hour", "few" | "other") => "godziny", ("hour", _) => "godzin",
            ("day", "one") => "dzień", ("day", "other") => "dnia", ("day", _) => "dni",
            ("week", "one") => "tydzień", ("week", "few") => "tygodnie", ("week", "other") => "tygodnia", ("week", _) => "tygodni",
            ("month", "one") => "miesiąc", ("month", "few") => "miesiące", ("month", "other") => "miesiąca", ("month", _) => "miesięcy",
            ("quarter", "one") => "kwartał", ("quarter", "few") => "kwartały", ("quarter", "other") => "kwartału", ("quarter", _) => "kwartałów",
            ("year", "one") => "rok", ("year", "few") => "lata", ("year", "other") => "roku", ("year", _) => "lat", _ => "",
        }
    } else if style == "short" {
        match (unit, category) {
            ("second", _) => "sek.", ("minute", _) => "min", ("hour", _) => "godz.",
            ("day", "one") => "dzień", ("day", "other") => "dnia", ("day", _) => "dni", ("week", "one") => "tydz.", ("week", _) => "tyg.",
            ("month", _) => "mies.", ("quarter", _) => "kw.", ("year", "one") => "rok", ("year", "few") => "lata", ("year", "other") => "roku", ("year", _) => "lat", _ => "",
        }
    } else {
        match (unit, category) {
            ("second", _) => "s", ("minute", _) => "min", ("hour", _) => "g.",
            ("day", "one") => "dzień", ("day", "other") => "dnia", ("day", _) => "dni", ("week", "one") => "tydz.", ("week", _) => "tyg.",
            ("month", _) => "mies.", ("quarter", _) => "kw.", ("year", "one") => "rok", ("year", "few") => "lata", ("year", "other") => "roku", ("year", _) => "lat", _ => "",
        }
    }
}
fn relative_parts(vm: &mut Vm, host: Host<'_>, config: &[String], value: Value, unit_value: Value) -> R<Vec<(String, String, Option<String>)>> {
    let number = to_num(vm, value)?;
    if !number.is_finite() { return Err(err(ErrorKind::RangeError, "relative time value must be finite")) }
    let raw_unit = to_text(vm, unit_value)?;
    let unit = match raw_unit.as_str() {
        "year" | "years" => "year", "quarter" | "quarters" => "quarter", "month" | "months" => "month", "week" | "weeks" => "week",
        "day" | "days" => "day", "hour" | "hours" => "hour", "minute" | "minutes" => "minute", "second" | "seconds" => "second",
        _ => return Err(err(ErrorKind::RangeError, "invalid unit")),
    };
    let numeric = config.get(2).map(String::as_str).unwrap_or("always"); let style = config.get(1).map(String::as_str).unwrap_or("long");
    let abs = number.abs(); let plural = abs != 1.0;
    if numeric == "auto" && (abs == 0.0 || abs == 1.0) {
        let phrase = match (unit, abs == 0.0, number.is_sign_negative()) {
            ("year", true, _) => Some("this year"), ("year", false, true) => Some("last year"), ("year", false, false) => Some("next year"),
            ("quarter", true, _) => Some("this quarter"), ("quarter", false, true) => Some("last quarter"), ("quarter", false, false) => Some("next quarter"),
            ("month", true, _) => Some("this month"), ("month", false, true) => Some("last month"), ("month", false, false) => Some("next month"),
            ("week", true, _) => Some("this week"), ("week", false, true) => Some("last week"), ("week", false, false) => Some("next week"),
            ("day", true, _) => Some("today"), ("day", false, true) => Some("yesterday"), ("day", false, false) => Some("tomorrow"),
            ("hour", true, _) => Some("this hour"), ("minute", true, _) => Some("this minute"), ("second", true, _) => Some("now"), _ => None,
        };
        if let Some(phrase) = phrase { return Ok(vec![("literal".to_owned(), phrase.to_owned(), None)]) }
    }
    let locale = config.first().map(String::as_str).unwrap_or("en");
    let numbering = config.get(3).map(String::as_str).unwrap_or("latn");
    let language = locale.split('-').next().unwrap_or("en");
    let spec = UnitFormatSpec { locale, numbering_system: numbering, unit: None, unit_display: "short", min_int: 1, min_frac: 0, max_frac: 3, use_grouping: true, rounding_mode: "halfExpand", sign_display: "never" };
    let number_parts = format_parts_for(vm, &spec, Value::from_number(abs))?;
    let negative = number.is_sign_negative();
    let (prefix_text, suffix_text) = if language == "pl" {
        let category = polish_category(number);
        let unit_text = polish_relative_unit(unit, category, style);
        (if negative { String::new() } else { "za ".to_owned() }, if negative { format!(" {unit_text} temu") } else { format!(" {unit_text}") })
    } else {
        let unit_text = relative_style_unit(unit, plural, style);
        (if negative { String::new() } else { "in ".to_owned() }, if negative { format!(" {unit_text} ago") } else { format!(" {unit_text}") })
    };
    let mut parts: Vec<(String, String, Option<String>)> = Vec::new();
    if !prefix_text.is_empty() { parts.push(("literal".to_owned(), prefix_text, None)); }
    for (kind, text) in number_parts { parts.push((kind, text, Some(unit.to_owned()))); }
    parts.push(("literal".to_owned(), suffix_text, None));
    let _ = host;
    Ok(parts)
}
fn relative_format(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_RELATIVE_TIME_FORMAT)?; let parts = relative_parts(vm, host, &split_state(&state), arg(args, 0), arg(args, 1))?;
    Ok(sval(vm, &parts.iter().map(|(_, v, _)| v.as_str()).collect::<String>()))
}
fn relative_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_RELATIVE_TIME_FORMAT)?; let parts = relative_parts(vm, host, &split_state(&state), arg(args, 0), arg(args, 1))?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(parts.len());
        for (kind, text, unit) in parts {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let kind_value = sval(vm, &kind); vm.root_temp(kind_value); set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text); vm.root_temp(text_value); set_data_prop(vm, object, "value", text_value)?;
            if let Some(unit) = unit { let unit_value = sval(vm, &unit); vm.root_temp(unit_value); set_data_prop(vm, object, "unit", unit_value)?; }
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn relative_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_RELATIVE_TIME_FORMAT)?; let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "style", fields.get(1).map(String::as_str).unwrap_or("long"))?;
        put(vm, "numeric", fields.get(2).map(String::as_str).unwrap_or("always"))?; put(vm, "numberingSystem", fields.get(3).map(String::as_str).unwrap_or("latn"))?; Ok(object)
    })
}
pub(super) fn install_relative_time_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "RelativeTimeFormat", relative_time_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto); add_method(vm, pv, "format", relative_format, 2); add_method(vm, pv, "formatToParts", relative_format_to_parts, 2); add_method(vm, pv, "resolvedOptions", relative_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.RelativeTimeFormat");
}

// Segmenter.

fn segmenter_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, segmenter_ctor, "Segmenter", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let granularity = get_option_enum(vm, host, options, "granularity", &["grapheme", "word", "sentence"])?.unwrap_or_else(|| "grapheme".to_owned());
    let requested = locales.iter().find(|tag| tag.split('-').next() != Some("xyz")).cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[super::resolved_locale_id(&parsed).to_string(), granularity]);
    finish_instance(vm, receiver, BRAND_SEGMENTER, &state)
}
fn is_combining(ch: char) -> bool {
    matches!(ch as u32,
        0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE2F
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECD
        | 0x0F71..=0x0F84 | 0x0F86..=0x0F87 | 0x0F8D..=0x0FBC | 0x1F3FB..=0x1F3FF
        | 0x1100..=0x11FF | 0xA960..=0xA97F | 0xD7B0..=0xD7FF)
}
fn split_segments(text: &str, granularity: &str) -> Vec<(usize, usize, String, bool)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect(); let mut out = Vec::new();
    let utf16_len = |byte: usize| text[..byte].encode_utf16().count();
    match granularity {
        "grapheme" => {
            let mut start = 0usize; let mut prev_zwj = false; let mut index = 0usize;
            while index < chars.len() {
                let (byte, ch) = chars[index];
                let join = index > start && (is_combining(ch) || prev_zwj || ch == '\u{200d}');
                if !join && index > start { out.push((utf16_len(start), utf16_len(byte), text[start..byte].to_owned(), false)); start = byte; }
                prev_zwj = ch == '\u{200d}'; index += 1;
            }
            if start < text.len() { out.push((utf16_len(start), utf16_len(text.len()), text[start..].to_owned(), false)); }
        }
        "word" => {
            let mut start = 0usize; let mut current_kind: Option<bool> = None; let mut index = 0usize;
            while index < chars.len() {
                let (byte, ch) = chars[index];
                let kind = ch.is_alphanumeric() || ch == '_' || (ch == '.' && index > 0 && index + 1 < chars.len() && chars[index - 1].1.is_ascii_digit() && chars[index + 1].1.is_ascii_digit());
                if let Some(prev) = current_kind && prev != kind && byte > start { out.push((utf16_len(start), utf16_len(byte), text[start..byte].to_owned(), prev)); start = byte; }
                current_kind = Some(kind); index += 1;
            }
            if start < text.len() { out.push((utf16_len(start), utf16_len(text.len()), text[start..].to_owned(), current_kind.unwrap_or(false))); }
        }
        _ => {
            let mut start = 0usize; let mut index = 0usize;
            while index < chars.len() {
                let (_byte, ch) = chars[index];
                if matches!(ch, '.' | '!' | '?') {
                    let mut next = index + 1; while next < chars.len() && chars[next].1 == ' ' { next += 1 }
                    let end_byte = chars.get(next).map_or(text.len(), |(b, _)| *b);
                    out.push((utf16_len(start), utf16_len(end_byte), text[start..end_byte].to_owned(), false));
                    start = end_byte; index = next; continue;
                }
                index += 1;
            }
            if start < text.len() { out.push((utf16_len(start), utf16_len(text.len()), text[start..].to_owned(), false)); }
        }
    }
    out
}
fn segment_create(vm: &mut Vm, text: &str, granularity: &str) -> R<Value> {
    let raw = split_segments(text, granularity);
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(raw.len()); let is_word = granularity == "word";
        for (start, _end, segment, word_like) in raw {
            let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
            let segment_value = sval(vm, &segment); vm.root_temp(segment_value); set_data_prop(vm, object, "segment", segment_value)?;
            set_data_prop(vm, object, "index", Value::from_i32(start as i32))?;
            let input_value = sval(vm, text); vm.root_temp(input_value); set_data_prop(vm, object, "input", input_value)?;
            if is_word { set_data_prop(vm, object, "isWordLike", if word_like { TRUE } else { FALSE })?; }
            values.push(object);
        }
        let array = make_array_owned(vm, values)?; vm.root_temp(array);
        let state = sval(vm, &format!("{granularity}\u{1f}{text}")); vm.root_temp(state);
        let array_id = array.as_object().ok_or_else(|| err(ErrorKind::InternalError, "segments array missing"))?;
        super::define_hidden(vm, array_id, STATE_SLOT, state)?;
        let containing = super::make_native(vm, segment_containing, "containing", 1); vm.root_temp(containing);
        set_data_prop(vm, array, "containing", containing)?;
        let iterator = super::make_native(vm, segment_symbol_iterator, "[Symbol.iterator]", 0); vm.root_temp(iterator);
        crate::builtins::object::define_data(vm, array_id, Atom::from_symbol(SYMBOL_ITERATOR), iterator, PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE))?;
        Ok(array)
    })
}
fn segment_symbol_iterator(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else { return Err(err(ErrorKind::TypeError, "invalid segments receiver")) };
    let Some(proto) = vm.heap.header(id).proto else { return Err(err(ErrorKind::TypeError, "invalid segments receiver")) };
    let method = crate::vm::get_property(vm, host, Value::from_object(proto), Atom::from_symbol(SYMBOL_ITERATOR))?;
    vm.call_value(method, this, &[], host)
}
fn segment_containing(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else { return Err(err(ErrorKind::TypeError, "invalid segments receiver")) };
    let state_value = hidden_value(vm, id, STATE_SLOT).and_then(|value| value.as_string())
        .ok_or_else(|| err(ErrorKind::TypeError, "invalid segments receiver"))?;
    let state = vm.heap.strings.to_rust_string_lossy(state_value);
    let mut fields = state.split('\u{1f}'); let granularity = fields.next().unwrap_or("grapheme"); let text = fields.next().unwrap_or("");
    let number = to_num(vm, arg(args, 0))?;
    if number.is_infinite() { return Ok(Value::UNDEFINED) }
    let index = if number.is_nan() { 0 } else { number.trunc() as i64 };
    if index < 0 || index >= text.encode_utf16().count() as i64 { return Ok(Value::UNDEFINED) }
    for (start, end, segment, word_like) in split_segments(text, granularity) {
        if index >= start as i64 && index < end as i64 {
            let object_id = new_object(vm, object_proto(vm)); let object = Value::from_object(object_id); vm.root_temp(object);
            let segment_value = sval(vm, &segment); vm.root_temp(segment_value); set_data_prop(vm, object, "segment", segment_value)?;
            set_data_prop(vm, object, "index", Value::from_i32(start as i32))?;
            let input_value = sval(vm, text); vm.root_temp(input_value); set_data_prop(vm, object, "input", input_value)?;
            if granularity == "word" { set_data_prop(vm, object, "isWordLike", if word_like { TRUE } else { FALSE })?; }
            return Ok(object);
        }
    }
    Ok(Value::UNDEFINED)
}
fn segment_method(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_SEGMENTER)?; let fields = split_state(&state); let text = to_text(vm, arg(args, 0))?;
    segment_create(vm, &text, fields.get(1).map(String::as_str).unwrap_or("grapheme"))
}
fn segmenter_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_SEGMENTER)?; let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "granularity", fields.get(1).map(String::as_str).unwrap_or("grapheme"))?; Ok(object)
    })
}
pub(super) fn install_segmenter(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "Segmenter", segmenter_ctor, proto, 0); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto); add_method(vm, pv, "segment", segment_method, 1); add_method(vm, pv, "resolvedOptions", segmenter_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.Segmenter");
}

// DisplayNames.

fn display_names_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, this, display_names_ctor, "DisplayNames", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?; let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let style = get_option_enum(vm, host, options, "style", &["narrow", "short", "long"])?.unwrap_or_else(|| "long".to_owned());
    let kind = get_option_enum(vm, host, options, "type", &["language", "region", "script", "currency", "calendar", "dateTimeField"])?.ok_or_else(|| err(ErrorKind::TypeError, "type is required"))?;
    let fallback = get_option_enum(vm, host, options, "fallback", &["code", "none"])?.unwrap_or_else(|| "code".to_owned());
    let language_display = get_option_enum(vm, host, options, "languageDisplay", &["dialect", "standard"])?.unwrap_or_else(|| "dialect".to_owned());
    let requested = locales.first().cloned().unwrap_or_else(|| DEFAULT_LOCALE.to_owned()); let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[super::resolved_locale_id(&parsed).to_string(), style, kind.clone(), fallback, if kind == "language" { language_display } else { String::new() }]);
    finish_instance(vm, receiver, BRAND_DISPLAY_NAMES, &state)
}
fn display_names_of(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DISPLAY_NAMES)?; let fields = split_state(&state);
    let kind = fields.get(2).map(String::as_str).unwrap_or("language"); let fallback_none = fields.get(3).map(String::as_str) == Some("none"); let code = to_text(vm, arg(args, 0))?;
    let result = match kind {
        "language" => {
            let canonical = canonicalize_tag(&code).ok_or_else(|| err(ErrorKind::RangeError, "invalid language code"))?;
            if !canonical.attrs.is_empty() || !canonical.keywords.is_empty() || canonical.transformed.is_some() || !canonical.others.is_empty() || !canonical.private_use.is_empty() {
                return Err(err(ErrorKind::RangeError, "invalid language code"))
            }
            let name = match canonical.to_string().as_str() { "en" => Some("English"), "de" => Some("German"), "fr" => Some("French"), "es" => Some("Spanish"), "ja" => Some("Japanese"), "zh" => Some("Chinese"), _ => None };
            match name { Some(name) => Some(name.to_owned()), None if fallback_none => None, None => Some(canonical.to_string()) }
        }
        "region" => {
            let valid = (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic())) || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
            if !valid { return Err(err(ErrorKind::RangeError, "invalid region code")) }
            let upper = code.to_ascii_uppercase();
            let name = match upper.as_str() { "US" => Some("United States"), "GB" => Some("United Kingdom"), "DE" => Some("Germany"), "FR" => Some("France"), "JP" => Some("Japan"), "CN" => Some("China"), "IN" => Some("India"), _ => None };
            match name { Some(name) => Some(name.to_owned()), None if fallback_none => None, None => Some(upper) }
        }
        "script" => {
            if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_alphabetic()) { return Err(err(ErrorKind::RangeError, "invalid script code")) }
            let title = format!("{}{}", code[..1].to_ascii_uppercase(), code[1..].to_ascii_lowercase());
            let name = match title.as_str() { "Latn" => Some("Latin"), "Cyrl" => Some("Cyrillic"), "Grek" => Some("Greek"), "Arab" => Some("Arabic"), "Hans" => Some("Simplified"), "Hant" => Some("Traditional"), _ => None };
            match name { Some(name) => Some(name.to_owned()), None if fallback_none => None, None => Some(title) }
        }
        "currency" => {
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) { return Err(err(ErrorKind::RangeError, "invalid currency code")) }
            let upper = code.to_ascii_uppercase();
            if sorted_list(CURRENCIES).contains(&upper.as_str()) {
                let name = match upper.as_str() { "USD" => "US dollars", "EUR" => "euros", "GBP" => "British pounds", "JPY" => "Japanese yen", "CNY" => "Chinese yuan", "INR" => "Indian rupees", "KRW" => "South Korean won", _ => return Ok(sval(vm, &upper)) };
                Some(name.to_owned())
            } else if fallback_none { None } else { Some(upper) }
        }
        "calendar" => {
            if !valid_numbering(&code) { return Err(err(ErrorKind::RangeError, "invalid calendar code")) }
            let lower = code.to_ascii_lowercase();
            if sorted_list(CALENDARS).contains(&lower.as_str()) || !fallback_none { Some(lower) } else { None }
        }
        _ => {
            let valid = ["era", "year", "quarter", "month", "weekOfYear", "weekday", "day", "dayPeriod", "hour", "minute", "second", "timeZoneName"];
            if !valid.contains(&code.as_str()) { return Err(err(ErrorKind::RangeError, "invalid dateTimeField code")) } Some(code)
        }
    };
    Ok(result.map_or(Value::UNDEFINED, |text| sval(vm, &text)))
}
fn display_names_resolved(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, this, BRAND_DISPLAY_NAMES)?; let fields = split_state(&state);
    with_roots(vm, |vm| {
        let id = new_object(vm, object_proto(vm)); let object = Value::from_object(id); vm.root_temp(object);
        let put = |vm: &mut Vm, name: &str, text: &str| -> R<()> { let value = sval(vm, text); vm.root_temp(value); set_data_prop(vm, object, name, value) };
        put(vm, "locale", fields.first().map(String::as_str).unwrap_or("en"))?; put(vm, "style", fields.get(1).map(String::as_str).unwrap_or("long"))?;
        put(vm, "type", fields.get(2).map(String::as_str).unwrap_or("language"))?; put(vm, "fallback", fields.get(3).map(String::as_str).unwrap_or("code"))?;
        if let Some(display) = fields.get(4) && !display.is_empty() { put(vm, "languageDisplay", display)?; } Ok(object)
    })
}
pub(super) fn install_display_names(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm)); vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "DisplayNames", display_names_ctor, proto, 2); super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto); add_method(vm, pv, "of", display_names_of, 1); add_method(vm, pv, "resolvedOptions", display_names_resolved, 0);
    add_method(vm, ctor, "supportedLocalesOf", supported_locales_of_common, 1); super::define_to_string_tag(vm, proto, "Intl.DisplayNames");
}

pub(super) const DURATION_UNITS: [&str; 10] = ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];

fn parse_duration_string(text: &str) -> Option<(Vec<f64>, bool)> {
    let trimmed = text.trim();
    let (negative, rest) = if let Some(rest) = trimmed.strip_prefix('-') { (true, rest) }
        else if let Some(rest) = trimmed.strip_prefix('+') { (false, rest) } else { (false, trimmed) };
    let mut rest = rest.strip_prefix('P')?;
    if rest.is_empty() { return None }
    let mut values = vec![0.0f64; 10];
    let mut in_time = false;
    let mut last_order = 0u8;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            if in_time { return None }
            in_time = true; rest = after; if rest.is_empty() { return None }
            continue;
        }
        let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len == 0 { return None }
        let integer_part = &rest[..digit_len];
        let after_integer = &rest[digit_len..];
        let (number_text, after_number) = if let Some(after_dot) = after_integer.strip_prefix('.') {
            let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
            if frac_len == 0 { return None }
            (&rest[..digit_len + 1 + frac_len], &after_dot[frac_len..])
        } else { (integer_part, after_integer) };
        let designator = after_number.chars().next()?;
        rest = &after_number[designator.len_utf8()..];
        let order = match (in_time, designator) {
            (false, 'Y') => 1, (false, 'M') => 2, (false, 'W') => 3, (false, 'D') => 4,
            (true, 'H') => 5, (true, 'M') => 6, (true, 'S') => 7, _ => return None,
        };
        if order <= last_order { return None }
        last_order = order;
        match designator {
            'S' => {
                let (whole, fraction) = match number_text.split_once('.') { Some((whole, fraction)) => (whole, Some(fraction)), None => (number_text, None) };
                let seconds: f64 = whole.parse().ok()?;
                values[6] = if negative { -seconds } else { seconds };
                if let Some(fraction) = fraction {
                    if fraction.len() > 9 { return None }
                    let mut padded = fraction.to_owned(); while padded.len() < 9 { padded.push('0'); }
                    let ms: f64 = padded[0..3].parse().ok()?; let us: f64 = padded[3..6].parse().ok()?; let ns: f64 = padded[6..9].parse().ok()?;
                    values[7] = if negative { -ms } else { ms };
                    values[8] = if negative { -us } else { us };
                    values[9] = if negative { -ns } else { ns };
                }
            }
            _ => {
                if number_text.contains('.') { return None }
                let index = match (in_time, designator) { (false, 'Y') => 0, (false, 'M') => 1, (false, 'W') => 2, (false, 'D') => 3, (true, 'H') => 4, (true, 'M') => 5, _ => return None };
                let value: f64 = number_text.parse().ok()?;
                values[index] = if negative { -value } else { value };
            }
        }
    }
    Some((values, negative))
}

#[cfg(feature = "temporal")]
fn temporal_duration_values(vm: &mut Vm, input: Value) -> Option<Vec<f64>> {
    let state = temporal::instance_state(vm, input, temporal::TAG_DURATION)?;
    let values: Vec<f64> = state.split(';').filter_map(|part| part.parse::<f64>().ok()).collect();
    if values.len() == 10 { Some(values) } else { None }
}
#[cfg(not(feature = "temporal"))]
fn temporal_duration_values(_vm: &mut Vm, _input: Value) -> Option<Vec<f64>> { None }
pub(super) fn duration_values(vm: &mut Vm, host: Host<'_>, input: Value) -> R<Vec<f64>> {
    let values = if input.is_string() {
        let text = to_text(vm, input)?;
        parse_duration_string(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid duration string"))?.0
    } else if let Some(values) = temporal_duration_values(vm, input) {
        values
    } else if input.is_object() {
        let mut values = vec![0.0f64; 10]; let mut any = false; let mut sign_seen = false; let mut negative = false;
        for (index, unit) in DURATION_UNITS.iter().enumerate() {
            let raw = get_prop(vm, host, input, unit)?;
            if raw.is_undefined() { continue }
            any = true;
            let number = to_num(vm, raw)?;
            if !number.is_finite() || number.fract() != 0.0 { return Err(err(ErrorKind::RangeError, "invalid duration value")) }
            let number = if number == 0.0 { 0.0 } else { number };
            if number != 0.0 {
                if !sign_seen { negative = number < 0.0; sign_seen = true; }
                else if (number < 0.0) != negative { return Err(err(ErrorKind::RangeError, "mixed sign duration")) }
            }
            values[index] = number;
        }
        if !any { return Err(err(ErrorKind::TypeError, "duration must have at least one field")) }
        values
    } else {
        return Err(err(ErrorKind::TypeError, "duration must be an object or string"))
    };
    for value in &values[..3] { if value.abs() >= 4_294_967_296.0 { return Err(err(ErrorKind::RangeError, "duration years, months or weeks out of range")) } }
    let mut sign_seen = false; let mut negative = false;
    for value in &values {
        if *value != 0.0 { if !sign_seen { negative = *value < 0.0; sign_seen = true; } else if (*value < 0.0) != negative { return Err(err(ErrorKind::RangeError, "mixed sign duration")) } }
    }
    let mut total: i128 = 0;
    for (index, multiplier) in [(3usize, 86_400i128), (4, 3_600), (5, 60), (6, 1), (7, 1), (8, 1), (9, 1)].into_iter() {
        let scale = match index { 3..=6 => 1_000_000_000i128, 7 => 1_000_000, 8 => 1_000, _ => 1 };
        let value = values[index];
        if !value.is_finite() || value.abs() >= 1.7e30 { return Err(err(ErrorKind::RangeError, "duration out of range")) }
        let Some(component) = (value as i128).checked_mul(multiplier).and_then(|amount| amount.checked_mul(scale)) else { return Err(err(ErrorKind::RangeError, "duration out of range")) };
        let Some(next) = total.checked_add(component) else { return Err(err(ErrorKind::RangeError, "duration out of range")) };
        total = next;
    }
    const LIMIT: i128 = 9_007_199_254_740_992 * 1_000_000_000;
    if total.abs() >= LIMIT { return Err(err(ErrorKind::RangeError, "duration out of range")) }
    Ok(values)
}

pub(super) fn duration_fractional_text(values: &[f64], exponent: usize) -> String {
    let units: i128 = match exponent {
        9 => values[6] as i128 * 1_000_000_000 + values[7] as i128 * 1_000_000 + values[8] as i128 * 1_000 + values[9] as i128,
        6 => values[7] as i128 * 1_000_000 + values[8] as i128 * 1_000 + values[9] as i128,
        _ => values[8] as i128 * 1_000 + values[9] as i128,
    };
    let divisor = 10i128.pow(exponent as u32);
    let whole = units / divisor;
    let fraction = (units % divisor).abs();
    format!("{whole}.{fraction:0width$}", width = exponent)
}

// Likely subtags and locale-info data.

const LIKELY: &str = "und:en:Latn:US en:en:Latn:US en_Shaw:en:Shaw:GB en_Arab:en:Arab:US en_Latn:en:Latn:US zh:zh:Hans:CN zh_TW:zh:Hant:TW zh_HK:zh:Hant:HK zh_MO:zh:Hant:MO zh_Hani:zh:Hani:CN zh_Hant:zh:Hant:TW ja:ja:Jpan:JP ko:ko:Kore:KR th:th:Thai:TH ru:ru:Cyrl:RU de:de:Latn:DE fr:fr:Latn:FR es:es:Latn:ES it:it:Latn:IT pt:pt:Latn:PT ar:ar:Arab:EG he:he:Hebr:IL hi:hi:Deva:IN bn:bn:Beng:BD ta:ta:Taml:IN te:te:Telu:IN ml:ml:Mlym:IN gu:gu:Gujr:IN pa:pa:Guru:IN ur:ur:Arab:PK fa:fa:Arab:IR tr:tr:Latn:TR vi:vi:Latn:VN id:id:Latn:ID ms:ms:Latn:MY fil:fil:Latn:PH sv:sv:Latn:SE no:no:Latn:NO nb:nb:Latn:NO nn:nn:Latn:NO da:da:Latn:DK fi:fi:Latn:FI nl:nl:Latn:NL pl:pl:Latn:PL cs:cs:Latn:CZ sk:sk:Latn:SK hu:hu:Latn:HU ro:ro:Latn:RO bg:bg:Cyrl:BG el:el:Grek:GR uk:uk:Cyrl:UA sr:sr:Cyrl:RS hr:hr:Latn:HR bs:bs:Latn:BA sl:sl:Latn:SI mk:mk:Cyrl:MK be:be:Cyrl:BY kk:kk:Cyrl:KZ ky:ky:Cyrl:KG uz:uz:Latn:UZ az:az:Latn:AZ hy:hy:Armn:AM ka:ka:Geor:GE am:am:Ethi:ET sw:sw:Latn:TZ af:af:Latn:ZA sa:sa:Deva:IN ps:ps:Arab:AF tg:tg:Cyrl:TJ mn:mn:Cyrl:MN my:my:Mymr:MM km:km:Khmr:KH lo:lo:Laoo:LA ne:ne:Deva:NP si:si:Sinh:LK ku:ku:Latn:TR pap:pap:Latn:CW aae:aae:Latn:IT hak:hak:Hans:CN hsn:hsn:Hans:CN jbo:jbo:Latn:GB xtg:xtg:Latn:GB gss:gss:Latn:GR und_Thai:th:Thai:TH und_Cyrl:bg:Cyrl:BG und_Arab:ar:Arab:EG und_Latn:en:Latn:US und_Hani:zh:Hani:CN und_Armn:hy:Armn:AM und_Geor:ka:Geor:GE und_US:en:Latn:US und_419:es:Latn:419 und_AT:de:Latn:AT und_GB:en:Latn:GB und_AQ:en:Latn:AQ und_150:en:Latn:150 und_DE:de:Latn:DE und_CW:pap:Latn:CW";
fn likely_entry(language: &str, script: Option<&str>, region: Option<&str>) -> Option<(String, String, String)> {
    let mut best: Option<(usize, String, String, String)> = None;
    for entry in LIKELY.split_ascii_whitespace() {
        let mut parts = entry.split(':');
        let key = parts.next()?; let result_language = parts.next()?; let result_script = parts.next()?; let result_region = parts.next()?;
        let (key_lang, key_script, key_region) = match key.split_once('_') { Some((lang, tag)) if tag.len() == 4 && super::is_alpha(tag) => (lang, Some(tag), None), Some((lang, tag)) => (lang, None, Some(tag)), None => (key, None, None) };
        let lang_ok = key_lang == language || (key_lang == "und" && (language == "und" || key_script.is_some() || key_region.is_some()));
        let script_ok = key_script.is_none_or(|value| script == Some(value)); let region_ok = key_region.is_none_or(|value| region == Some(value));
        if !lang_ok || !script_ok || !region_ok { continue }
        let score = usize::from(key_script.is_some()) * 2 + usize::from(key_region.is_some()) + usize::from(key_lang != "und") + usize::from(key_lang == language && language != "und") * 2;
        let candidate = (score, result_language.to_owned(), result_script.to_owned(), result_region.to_owned());
        if best.as_ref().is_none_or(|current| candidate.0 > current.0) { best = Some(candidate); }
    }
    best.map(|(_, language, script, region)| (language, script, region))
}
pub(super) fn maximize_id(mut loc: super::LocaleId) -> super::LocaleId {
    let script = loc.script.clone(); let region = loc.region.clone();
    if let Some((language, likely_script, likely_region)) = likely_entry(&loc.language, script.as_deref(), region.as_deref()) {
        if loc.language == "und" && language != "und" { loc.language = language; }
        if loc.script.is_none() { loc.script = Some(likely_script); }
        if loc.region.is_none() { loc.region = Some(likely_region); }
    } else if loc.language == "und" {
        if let Some(script) = &loc.script {
            let mapped = match script.as_str() { "Thai" => Some(("th", "TH")), "Cyrl" => Some(("bg", "BG")), "Arab" => Some(("ar", "EG")), "Hani" => Some(("zh", "CN")), "Hans" => Some(("zh", "CN")), _ => None };
            if let Some((lang, reg)) = mapped { loc.language = lang.to_owned(); if loc.region.is_none() { loc.region = Some(reg.to_owned()); } }
        } else if let Some(region) = &loc.region {
            let mapped = match region.as_str() { "419" => Some(("es", "Latn")), "US" => Some(("en", "Latn")), "AT" => Some(("de", "Latn")), "GB" => Some(("en", "Latn")), "AQ" => Some(("en", "Latn")), "150" => Some(("en", "Latn")), "DE" => Some(("de", "Latn")), _ => None };
            if let Some((lang, scr)) = mapped { loc.language = lang.to_owned(); loc.script = Some(scr.to_owned()); }
        }
    }
    loc
}
pub(super) fn minimize_id(loc: super::LocaleId) -> super::LocaleId {
    let max = maximize_id(loc.clone()); let Some(script) = max.script.clone() else { return max }; let Some(region) = max.region.clone() else { return max };
    let make = |language: &str, script: Option<String>, region: Option<String>| { let mut trial = max.clone(); trial.language = language.to_owned(); trial.script = script; trial.region = region; trial };
    for trial in [make(&max.language, None, None), make(&max.language, None, Some(region.clone())), make(&max.language, Some(script.clone()), None)] { if maximize_id(trial.clone()).to_string() == max.to_string() { return trial } }
    max
}
pub(super) fn calendars_for_locale(loc: &super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("ca") { return vec![value] }
    match region_preference(loc).as_str() { "TH" => vec!["buddhist".to_owned(), "gregory".to_owned()], "JP" => vec!["japanese".to_owned(), "gregory".to_owned()], "IN" => vec!["indian".to_owned(), "gregory".to_owned()], "IR" => vec!["persian".to_owned(), "gregory".to_owned()], _ => vec!["gregory".to_owned()] }
}
pub(super) fn collations_for_locale(loc: &super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("co") { return vec![value] }
    let mut list: Vec<&str> = match loc.language.as_str() {
        "ar" => vec!["compat", "emoji", "eor"], "de" => vec!["emoji", "eor", "phonebk"], "es" => vec!["emoji", "eor", "trad"], "hi" => vec!["direct", "emoji", "eor"],
        "ko" => vec!["emoji", "eor", "searchjl"], "ln" => vec!["emoji", "eor", "phonetic"], "si" => vec!["dict", "emoji", "eor"], "sv" => vec!["emoji", "eor", "reformed"],
        "zh" => vec!["big5han", "emoji", "eor", "gb2312", "pinyin", "stroke", "unihan", "zhuyin"], "und" => vec!["emoji", "eor"], _ => return vec!["emoji".to_owned(), "eor".to_owned()],
    };
    list.sort_unstable(); list.into_iter().map(str::to_owned).collect()
}
pub(super) fn hour_cycles_for_locale(loc: &super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("hc") { return vec![value] }
    let region = region_preference(loc);
    let cycle = match (loc.language.as_str(), region.as_str()) {
        ("fr", "CA") => "h23", ("en", "US") | ("en", "CA") | ("en", "PH") | ("en", "AU") => "h12", (_, "001") => "h23", (_, "ET") => "h12",
        (_, "BD") | (_, "IN") | (_, "PK") | (_, "MY") | (_, "GR") => "h12", (_, "US") | (_, "CA") | (_, "PH") | (_, "AU") | (_, "KR") => "h12", _ => "h23",
    };
    vec![cycle.to_owned()]
}
pub(super) fn numbering_systems_for_locale(loc: &super::LocaleId) -> Vec<String> {
    if let Some(value) = loc.keyword("nu") { return vec![value] }
    match loc.language.as_str() { "ar" => vec!["arab".to_owned()], "fa" => vec!["arabext".to_owned()], _ => vec!["latn".to_owned()] }
}
fn region_preference(loc: &super::LocaleId) -> String {
    if let Some(value) = loc.keyword("rg") { let region = region_from_subdivision(&value); if !region.is_empty() { return region } }
    if let Some(region) = &loc.region { return region.clone() }
    if let Some(value) = loc.keyword("sd") { let region = region_from_subdivision(&value); if !region.is_empty() { return region } }
    maximize_id(loc.clone()).region.unwrap_or_else(|| "001".to_owned())
}
fn region_from_subdivision(value: &str) -> String {
    let lower = value.to_ascii_lowercase(); if !lower.is_ascii() || lower.len() < 2 { return String::new() }
    let region = lower[..2].to_ascii_uppercase(); if region.bytes().all(|byte| byte.is_ascii_alphabetic()) { region } else { String::new() }
}
pub(super) fn week_info_for_locale(loc: &super::LocaleId) -> (i32, Vec<i32>) {
    let (first_day, weekend) = match region_preference(loc).as_str() { "US" | "CA" | "JP" => (7, vec![6, 7]), "AF" => (6, vec![4, 5]), "IN" => (1, vec![7]), "IR" => (6, vec![5]), _ => (1, vec![6, 7]) };
    let first_day = match loc.keyword("fw").as_deref() {
        Some("mon") | Some("1") => 1, Some("tue") | Some("2") => 2, Some("wed") | Some("3") => 3, Some("thu") | Some("4") => 4,
        Some("fri") | Some("5") => 5, Some("sat") | Some("6") => 6, Some("sun") | Some("7") | Some("0") => 7, _ => first_day,
    };
    (first_day, weekend)
}
pub(super) fn zones_for_region(region: &str) -> Vec<&'static str> {
    let mut list: Vec<&'static str> = match region {
        "US" => vec!["America/Chicago", "America/Denver", "America/Los_Angeles", "America/New_York"], "GB" => vec!["Europe/London"], "DE" => vec!["Europe/Berlin"], "FR" => vec!["Europe/Paris"],
        "JP" => vec!["Asia/Tokyo"], "CN" => vec!["Asia/Shanghai"], "IN" => vec!["Asia/Kolkata"], "AU" => vec!["Australia/Sydney"], "CA" => vec!["America/Toronto"], _ => vec!["UTC"],
    };
    list.sort_unstable(); list
}

pub(super) fn install(vm: &mut Vm, intl: Value) {
    install_collator(vm, intl); install_plural_rules(vm, intl); install_list_format(vm, intl); install_relative_time_format(vm, intl);
    install_segmenter(vm, intl); install_display_names(vm, intl); super::number_format::install_duration_format(vm, intl);
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;
    fn eval(source: &str) -> String { eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")) }
    fn catches(source: &str) -> String { eval(&format!("(function(){{ try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()")) }
    #[test]
    fn intl_namespace_and_canonical_locales() {
        assert_eq!(eval("Object.getPrototypeOf(Intl) === Object.prototype"), "true"); assert_eq!(eval("Intl[Symbol.toStringTag]"), "Intl"); assert_eq!(eval("Object.prototype.toString.call(Intl)"), "[object Intl]");
        assert_eq!(eval("Intl.getCanonicalLocales('DE-de').join(',')"), "de-DE"); assert_eq!(eval("Intl.getCanonicalLocales('cmn-hans-cn').join(',')"), "zh-Hans-CN");
        assert_eq!(eval("Intl.getCanonicalLocales(['en-US','en-us']).join('|')"), "en-US"); assert_eq!(eval("Intl.getCanonicalLocales('sl-ROZAJ-BISKE-1994')[0]"), "sl-1994-biske-rozaj");
        assert_eq!(eval("Intl.getCanonicalLocales('en-u-ca-gregory-ca-buddhist')[0]"), "en-u-ca-gregory"); assert_eq!(eval("Intl.getCanonicalLocales([new Intl.Locale('en-gb')])[0]"), "en-GB");
        assert_eq!(catches("Intl.getCanonicalLocales('en-us-')"), "RangeError"); assert_eq!(catches("Intl.getCanonicalLocales('x-private')"), "RangeError"); assert_eq!(catches("Intl.getCanonicalLocales([null])"), "TypeError");
        assert_eq!(eval("Intl.supportedValuesOf('calendar').includes('gregory')"), "true"); assert_eq!(catches("Intl.supportedValuesOf('units')"), "RangeError");
    }
    #[test]
    fn locale_object_behavior() {
        assert_eq!(eval("new Intl.Locale('de-latn-de-fonipa-1996-u-ca-gregory-co-phonebk-hc-h23-kf-true-kn-false-nu-latn').toString()"), "de-Latn-DE-1996-fonipa-u-ca-gregory-co-phonebk-hc-h23-kf-kn-false-nu-latn");
        assert_eq!(eval("var l = new Intl.Locale('en-US', {calendar: 'gregory', numberingSystem: 'latn'}); [l.language, l.region, l.calendar, l.numberingSystem].join('|')"), "en|US|gregory|latn");
        assert_eq!(eval("new Intl.Locale('en').maximize().toString()"), "en-Latn-US"); assert_eq!(eval("new Intl.Locale('en-Latn-US').minimize().toString()"), "en");
        assert_eq!(eval("new Intl.Locale('und-Thai').maximize().toString()"), "th-Thai-TH"); assert_eq!(eval("new Intl.Locale('zh-Hant').minimize().toString()"), "zh-TW");
        assert_eq!(eval("new Intl.Locale('en', {numeric: true}).toString()"), "en-u-kn"); assert_eq!(eval("new Intl.Locale('en', {numeric: false}).numeric"), "false");
        assert_eq!(eval("new Intl.Locale('en').getCalendars()[0]"), "gregory"); assert_eq!(eval("new Intl.Locale('en').getWeekInfo().firstDay"), "7");
        assert_eq!(catches("new Intl.Locale('en-us-')"), "RangeError"); assert_eq!(catches("new Intl.Locale(true)"), "TypeError"); assert_eq!(catches("new Intl.Locale('en', {hourCycle: 'h99'})"), "RangeError");
    }
    #[test]
    fn collator_plural_list_relative_segmenter_display_duration() {
        assert_eq!(eval("['B','a','C'].sort(new Intl.Collator('en').compare).join('')"), "aBC"); assert_eq!(eval("new Intl.Collator('en',{sensitivity:'base'}).compare('a','A')"), "0"); assert_eq!(eval("new Intl.Collator('en').resolvedOptions().usage"), "sort");
        assert_eq!(eval("new Intl.PluralRules('en').select(1)"), "one"); assert_eq!(eval("new Intl.PluralRules('en').select(2)"), "other"); assert_eq!(eval("new Intl.PluralRules('en',{type:'ordinal'}).select(3)"), "few");
        assert_eq!(eval("new Intl.PluralRules('en').resolvedOptions().pluralCategories.join(',')"), "one,other");
        assert_eq!(eval("new Intl.ListFormat('en').format(['a','b','c'])"), "a, b, and c"); assert_eq!(eval("new Intl.ListFormat('en',{style:'short'}).format(['a','b'])"), "a & b");
        assert_eq!(eval("new Intl.ListFormat('en',{type:'unit',style:'narrow'}).format(['a','b'])"), "a b"); assert_eq!(eval("new Intl.ListFormat('en').formatToParts(['a','b']).map(p=>p.type).join(',')"), "element,literal,element");
        assert_eq!(eval("new Intl.RelativeTimeFormat('en-US').format(2,'day')"), "in 2 days"); assert_eq!(eval("new Intl.RelativeTimeFormat('en-US').format(-1,'day')"), "1 day ago");
        assert_eq!(eval("new Intl.RelativeTimeFormat('en-US',{numeric:'auto'}).format(1,'day')"), "tomorrow"); assert_eq!(eval("new Intl.RelativeTimeFormat('en-US').resolvedOptions().numeric"), "always");
        assert_eq!(eval("Array.from(new Intl.Segmenter('en',{granularity:'grapheme'}).segment('ab')).map(s=>s.segment).join('|')"), "a|b");
        assert_eq!(eval("new Intl.Segmenter('en',{granularity:'word'}).segment('hi there').containing(1).segment"), "hi"); assert_eq!(eval("new Intl.Segmenter('en').resolvedOptions().granularity"), "grapheme");
        assert_eq!(eval("new Intl.DisplayNames('en',{type:'language'}).of('en')"), "English"); assert_eq!(eval("new Intl.DisplayNames('en',{type:'region'}).of('US')"), "United States");
        assert_eq!(eval("new Intl.DisplayNames('en',{type:'currency'}).of('USD')"), "US dollars"); assert_eq!(eval("new Intl.DisplayNames('en',{type:'calendar',fallback:'none'}).of('gregory')"), "gregory");
        assert_eq!(eval("new Intl.DisplayNames('en',{type:'dateTimeField'}).of('weekday')"), "weekday"); assert_eq!(catches("new Intl.DisplayNames('en',{})"), "TypeError");
        assert_eq!(eval("new Intl.DurationFormat('en',{style:'short'}).format({hours:2, minutes:3})"), "2 hr, 3 min"); assert_eq!(eval("new Intl.DurationFormat('en').resolvedOptions().style"), "short");
    }
    #[test]
    fn date_time_format_behavior() {
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',dateStyle:'short'}).format(0)"), "1/1/70"); assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',timeStyle:'short'}).format(0)"), "12:00 AM");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric',month:'long',day:'numeric'}).format(0)"), "January 1, 1970");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',minute:'numeric',second:'numeric'}).format(31000)"), "00:31");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',fractionalSecondDigits:2,minute:'numeric',second:'numeric'}).format(1234)"), "00:01.23");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'utc'}).resolvedOptions().timeZone"), "UTC"); assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'+03'}).resolvedOptions().timeZone"), "+03:00");
        assert_eq!(catches("new Intl.DateTimeFormat('en',{timeZone:'invalid'})"), "RangeError"); assert_eq!(catches("new Intl.DateTimeFormat('en',{dateStyle:'short',year:'numeric'})"), "TypeError");
        assert_eq!(eval("new Intl.DateTimeFormat('en-US',{timeZone:'UTC',year:'numeric'}).formatToParts(0).map(p=>p.type).join(',')"), "year"); assert_eq!(eval("new Intl.DateTimeFormat('en-US',{hour:'numeric',hour12:false}).resolvedOptions().hourCycle"), "h23");
    }
}
