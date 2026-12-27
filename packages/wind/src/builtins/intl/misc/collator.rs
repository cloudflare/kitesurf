// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.Collator` construction, comparison, and resolved options.

use super::super::{
    BRAND_COLLATOR, DEFAULT_LOCALE, Host, ResolvedOptions, add_method, alloc_intl_instance,
    brand_state, canonicalize_locale_list, canonicalize_tag, field, get_option_bool,
    get_option_enum, get_option_string, install_intl_class, join_fields, make_bound_function,
    options_object, proto_for_call, to_text,
};
use super::split_state;
use crate::builtins::string::extra::collator::{TieBreak, compare_strings_shared};
use crate::builtins::{R, arg, with_roots};
use crate::value::Value;
use crate::vm::Vm;

fn compare_strings(a: &str, b: &str, config: &[String]) -> i32 {
    compare_strings_shared(a, b, config, false, TieBreak::Plain)
}
#[optimize(size)]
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
#[optimize(size)]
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
    make_bound_function(vm, id, collator_compare_call, 2)
}
#[optimize(size)]
fn collator_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_state(&state);
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text_or(vm, "locale", &config, 0, "")?;
        out.text_or(vm, "usage", &config, 4, "sort")?;
        out.text_or(vm, "sensitivity", &config, 1, "variant")?;
        out.boolean(vm, "ignorePunctuation", field(&config, 2, "") == "true")?;
        out.text_or(vm, "collation", &config, 3, "default")?;
        out.boolean(vm, "numeric", field(&config, 5, "") == "true")?;
        let case_first = field(&config, 7, "");
        let case_first = if case_first.is_empty() {
            "false"
        } else {
            case_first
        };
        out.text(vm, "caseFirst", case_first)?;
        Ok(out.finish())
    })
}
#[inline(never)]
#[optimize(size)]
pub(in super::super) fn install_collator(vm: &mut Vm, intl: Value) {
    install_intl_class(vm, intl, "Collator", collator_ctor, 0, |vm, pv| {
        add_method(vm, pv, "resolvedOptions", collator_resolved, 0);
        crate::builtins::object::add_accessor(
            vm,
            pv,
            "compare",
            Some(collator_compare_getter),
            None,
        );
    });
}
