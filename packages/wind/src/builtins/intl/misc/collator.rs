// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.Collator` construction, comparison, and resolved options.

use alloc::vec;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::super::formatter::locale_matcher;
use super::super::{
    BRAND_COLLATOR, Field, Host, ResolvedOptions, add_method, alloc_intl_instance, brand_state,
    canonicalize_locale_list, get_option_bool, get_option_enum, get_option_string,
    install_intl_class, join_fields, make_bound_function, options_object, requested_locale,
    split_fields, to_text, with_proto,
};
use crate::builtins::string::extra::collator::{TieBreak, compare_strings_shared};
use crate::builtins::{R, arg, with_roots};
use crate::value::Value;
use crate::vm::Vm;

fn compare_strings(a: &str, b: &str, config: &[String]) -> i32 {
    compare_strings_shared(a, b, config, false, TieBreak::Plain)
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
    with_proto(
        vm,
        host,
        this,
        collator_ctor,
        "Collator",
        |vm, host, proto| {
            let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
            let options = options_object(vm, arg(args, 1))?;
            let usage = get_option_enum(vm, host, options, "usage", &["sort", "search"])?
                .unwrap_or_else(|| "sort".to_owned());
            locale_matcher(vm, host, options)?;
            let requested = requested_locale(&locales);
            let parsed = super::super::canonicalize_tag(&requested).unwrap_or_default();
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
            let numeric =
                numeric_option.or_else(|| parsed.keyword("kn").map(|value| value != "false"));
            let ext_kf = parsed.keyword("kf").map(|value| {
                if value == "true" {
                    String::new()
                } else {
                    value
                }
            });
            let case_first = case_first_option.clone().or(ext_kf.clone());
            let mut resolved = super::super::resolved_locale_id(&parsed);
            if parsed.keyword("co").is_some() {
                if ext_co.as_deref() == Some(collation.as_str()) {
                    resolved.set_keyword("co", collation.clone());
                } else {
                    resolved.remove_keyword("co");
                }
            }
            if parsed.keyword("kn").is_some() {
                match &numeric {
                    Some(value) => resolved.set_keyword("kn", value.to_string()),
                    None => resolved.remove_keyword("kn"),
                }
                if numeric_option.is_some() && numeric != parsed.keyword("kn").map(|v| v != "false")
                {
                    resolved.remove_keyword("kn");
                }
            }
            if parsed.keyword("kf").is_some()
                && let Some(opt) = &case_first_option
                && ext_kf.as_deref() != Some(opt.as_str())
            {
                resolved.remove_keyword("kf");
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
                case_first
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "false".to_owned()),
            ]);
            alloc_intl_instance(vm, proto, BRAND_COLLATOR, &state)
        },
    )
}
fn collator_compare_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_fields(&state);
    let a = to_text(vm, host, arg(args, 0))?;
    let b = to_text(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(compare_strings(&a, &b, &config)))
}
fn collator_compare_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (id, _) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    make_bound_function(vm, id, collator_compare_call, 2)
}
#[rustfmt::skip]
const RESOLVED_FIELDS: &[Field] = &[
    Field::Text("locale", 0, ""), Field::Text("usage", 4, "sort"),
    Field::Text("sensitivity", 1, "variant"), Field::Flag("ignorePunctuation", 2),
    Field::Text("collation", 3, "default"), Field::Flag("numeric", 5),
    Field::Text("caseFirst", 7, "false"),
];
fn collator_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_COLLATOR)?;
    let config = split_fields(&state);
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.fields(vm, &config, RESOLVED_FIELDS)?;
        Ok(out.finish())
    })
}
#[inline(never)]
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
