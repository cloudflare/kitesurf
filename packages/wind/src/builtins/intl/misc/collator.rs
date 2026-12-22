// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.Collator` construction, comparison, and resolved options.

use super::super::{
    BRAND_COLLATOR, BOUND_SLOT, DEFAULT_LOCALE, Host, add_method, alloc_intl_instance, brand_state,
    canonicalize_locale_list, canonicalize_tag, get_option_bool, get_option_enum,
    get_option_string, install_constructor, join_fields, make_bound_function, new_object,
    object_proto, options_object, proto_for_call, set_data_prop, to_text,
};
use super::{split_state, supported_locales_of_common};
use crate::builtins::{FALSE, R, TRUE, arg, sval, with_roots};
use crate::value::Value;
use crate::vm::Vm;

fn de_normalize(text: &str) -> String {
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(text)
        .into_owned()
}
fn is_mark(ch: char) -> bool {
    matches!(ch as u32, 0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}
fn strip_marks(text: &str) -> String {
    text.chars().filter(|ch| !is_mark(*ch)).collect()
}
fn strip_punctuation(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric() || is_mark(*ch))
        .collect()
}
fn expand_umlauts(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            'ä' | 'Ä' => out.push_str("ae"),
            'ö' | 'Ö' => out.push_str("oe"),
            'ü' | 'Ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            other => out.push(other),
        }
    }
    out
}
fn primary_key(text: &str, config: &[String]) -> String {
    let mut raw = if config.get(2).map(String::as_str) == Some("true") {
        strip_punctuation(text)
    } else {
        text.to_owned()
    };
    let collation = config.get(3).map(String::as_str).unwrap_or("default");
    let usage = config.get(4).map(String::as_str).unwrap_or("sort");
    let language = config.get(6).map(String::as_str).unwrap_or("en");
    if collation == "phonebk" || (usage == "search" && language == "de") {
        raw = expand_umlauts(&raw);
    }
    strip_marks(&de_normalize(&raw)).to_lowercase()
}
fn compare_primary(a: &str, b: &str, numeric: bool) -> i32 {
    if !numeric {
        return match a.cmp(b) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ac.len() && j < bc.len() {
        if ac[i].is_ascii_digit() && bc[j].is_ascii_digit() {
            let mut i2 = i;
            while i2 < ac.len() && ac[i2].is_ascii_digit() {
                i2 += 1
            }
            let mut j2 = j;
            while j2 < bc.len() && bc[j2].is_ascii_digit() {
                j2 += 1
            }
            let an: u128 = ac[i..i2].iter().collect::<String>().parse().unwrap_or(0);
            let bn: u128 = bc[j..j2].iter().collect::<String>().parse().unwrap_or(0);
            if an != bn {
                return if an < bn { -1 } else { 1 };
            }
            i = i2;
            j = j2;
            continue;
        }
        if ac[i] != bc[j] {
            return if ac[i] < bc[j] { -1 } else { 1 };
        }
        i += 1;
        j += 1;
    }
    match i.cmp(&j) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
    }
}
fn compare_strings(a: &str, b: &str, config: &[String]) -> i32 {
    let sensitivity = config.get(1).map(String::as_str).unwrap_or("variant");
    let numeric = config.get(5).map(String::as_str) == Some("true");
    let filtered_a;
    let filtered_b;
    let (a, b) = if config.get(2).map(String::as_str) == Some("true") {
        filtered_a = strip_punctuation(a);
        filtered_b = strip_punctuation(b);
        (filtered_a.as_str(), filtered_b.as_str())
    } else {
        (a, b)
    };
    let primary = compare_primary(&primary_key(a, config), &primary_key(b, config), numeric);
    if primary != 0 || sensitivity == "base" {
        return primary;
    }
    let an = de_normalize(a);
    let bn = de_normalize(b);
    if sensitivity == "accent" {
        return match an.to_lowercase().cmp(&bn.to_lowercase()) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    if sensitivity == "case" {
        let ac: String = strip_marks(&an)
            .chars()
            .map(|c| {
                if c.is_uppercase() {
                    'A'
                } else if c.is_lowercase() {
                    'a'
                } else {
                    c
                }
            })
            .collect();
        let bc: String = strip_marks(&bn)
            .chars()
            .map(|c| {
                if c.is_uppercase() {
                    'A'
                } else if c.is_lowercase() {
                    'a'
                } else {
                    c
                }
            })
            .collect();
        return match ac.cmp(&bc) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
    }
    match an.cmp(&bn) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
    }
}
fn collator_collations(locale: &str) -> Vec<&'static str> {
    match locale.split('-').next().unwrap_or("en") {
        "ar" => vec!["compat", "emoji", "eor"],
        "de" => vec!["emoji", "eor", "phonebk"],
        "es" => vec!["emoji", "eor", "trad"],
        "hi" => vec!["direct", "emoji", "eor"],
        "ko" => vec!["emoji", "eor", "searchjl"],
        "ln" => vec!["emoji", "eor", "phonetic"],
        "si" => vec!["dict", "emoji", "eor"],
        "sv" => vec!["emoji", "eor", "reformed"],
        "zh" => vec![
            "big5han", "emoji", "eor", "gb2312", "pinyin", "stroke", "unihan", "zhuyin",
        ],
        _ => vec!["ducet", "emoji", "eor"],
    }
}
fn collator_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let proto = proto_for_call(vm, host, this, collator_ctor, "Collator")?;
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(proto));
        let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
        let options = options_object(vm, arg(args, 1))?;
        let usage = get_option_enum(vm, host, options, "usage", &["sort", "search"])?
            .unwrap_or_else(|| "sort".to_owned());
        let _matcher =
            get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
        let requested = locales
            .first()
            .cloned()
            .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
        let parsed = canonicalize_tag(&requested).unwrap_or_default();
        let language = parsed.language.clone();
        let supported = collator_collations(&requested);
        let ext_co = parsed.keyword("co").filter(|value| {
            value != "standard" && value != "search" && supported.contains(&value.as_str())
        });
        let option_co = get_option_string(vm, host, options, "collation")?
            .map(|value| value.to_ascii_lowercase())
            .filter(|value| {
                value != "standard" && value != "search" && supported.contains(&value.as_str())
            });
        let numeric_option = get_option_bool(vm, host, options, "numeric")?;
        let case_first_option =
            get_option_enum(vm, host, options, "caseFirst", &["upper", "lower", "false"])?;
        let sensitivity = get_option_enum(
            vm,
            host,
            options,
            "sensitivity",
            &["base", "accent", "case", "variant"],
        )?
        .unwrap_or_else(|| "variant".to_owned());
        let ignore_option = get_option_bool(vm, host, options, "ignorePunctuation")?;
        let ignore_punctuation = ignore_option.unwrap_or(language == "th");
        let collation = match (&option_co, &ext_co) {
            (Some(option), _) => option.clone(),
            (None, Some(ext)) => ext.clone(),
            _ => "default".to_owned(),
        };
        let numeric = numeric_option.or_else(|| parsed.keyword("kn").map(|value| value != "false"));
        let case_first = case_first_option.clone().or_else(|| {
            parsed.keyword("kf").map(|value| {
                if value == "true" {
                    String::new()
                } else {
                    value
                }
            })
        });
        let mut resolved = super::super::resolved_locale_id(&parsed);
        if parsed.keyword("co").is_some() {
            if collation == ext_co.clone().unwrap_or_default() && ext_co.is_some() {
                resolved.set_keyword("co", collation.clone());
            } else {
                resolved.remove_keyword("co");
            }
        }
        if parsed.keyword("kn").is_some() {
            match &numeric {
                Some(value) => resolved.set_keyword(
                    "kn",
                    if *value {
                        "true".to_owned()
                    } else {
                        "false".to_owned()
                    },
                ),
                None => resolved.remove_keyword("kn"),
            }
            if numeric_option.is_some() && numeric != parsed.keyword("kn").map(|v| v != "false") {
                resolved.remove_keyword("kn");
            }
        }
        if parsed.keyword("kf").is_some() {
            let ext_value = parsed.keyword("kf").map(|value| {
                if value == "true" {
                    String::new()
                } else {
                    value
                }
            });
            if let Some(opt) = &case_first_option
                && ext_value.as_deref() != Some(opt.as_str())
            {
                resolved.remove_keyword("kf");
            }
        }
        for key in ["ka", "kb", "kc", "kh", "kk", "kr", "ks", "vt", "hc"] {
            resolved.remove_keyword(key);
        }
        let state = join_fields(&[
            resolved.to_string(),
            sensitivity,
            ignore_punctuation.to_string(),
            collation,
            usage,
            numeric.map(|v| v.to_string()).unwrap_or_default(),
            language,
            case_first.unwrap_or_default(),
        ]);
        alloc_intl_instance(vm, proto, BRAND_COLLATOR, &state)
    })
}
fn collator_compare_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_state(&state);
    let a = to_text(vm, host, arg(args, 0))?;
    let b = to_text(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(compare_strings(&a, &b, &config)))
}
fn collator_compare_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    make_bound_function(vm, id, BOUND_SLOT, collator_compare_call, this, "", 2)
}
fn collator_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_state(&state);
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
            config.first().map(String::as_str).unwrap_or(""),
        )?;
        put(
            vm,
            "usage",
            config.get(4).map(String::as_str).unwrap_or("sort"),
        )?;
        put(
            vm,
            "sensitivity",
            config.get(1).map(String::as_str).unwrap_or("variant"),
        )?;
        set_data_prop(
            vm,
            object,
            "ignorePunctuation",
            if config.get(2).map(String::as_str) == Some("true") {
                TRUE
            } else {
                FALSE
            },
        )?;
        put(
            vm,
            "collation",
            config.get(3).map(String::as_str).unwrap_or("default"),
        )?;
        set_data_prop(
            vm,
            object,
            "numeric",
            if config.get(5).map(String::as_str) == Some("true") {
                TRUE
            } else {
                FALSE
            },
        )?;
        let case_first = config
            .get(7)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("false");
        put(vm, "caseFirst", case_first)?;
        Ok(object)
    })
}
pub(in super::super) fn install_collator(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "Collator", collator_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    add_method(
        vm,
        Value::from_object(proto),
        "resolvedOptions",
        collator_resolved,
        0,
    );
    crate::builtins::object::add_accessor(
        vm,
        Value::from_object(proto),
        "compare",
        Some(collator_compare_getter),
        None,
    );
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.Collator");
}
