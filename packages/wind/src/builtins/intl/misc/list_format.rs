// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.ListFormat` formatting, parts, and resolved options.

use super::super::{
    BRAND_LIST_FORMAT, DEFAULT_LOCALE, Host, add_method, brand_state, canonicalize_locale_list,
    canonicalize_tag, finish_instance, get_option_enum, install_constructor, join_fields,
    make_array_owned, new_object, object_proto, options_object_strict, receiver_for_call,
    set_data_prop,
};
use super::{split_state, supported_locales_of_common};
use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{R, arg, err, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

fn list_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, list_format_ctor, "ListFormat", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = get_option_enum(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kind = get_option_enum(
        vm,
        host,
        options,
        "type",
        &["conjunction", "disjunction", "unit"],
    )?
    .unwrap_or_else(|| "conjunction".to_owned());
    let style = get_option_enum(vm, host, options, "style", &["long", "short", "narrow"])?
        .unwrap_or_else(|| "long".to_owned());
    let requested = locales
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned());
    let parsed = canonicalize_tag(&requested).unwrap_or_default();
    let state = join_fields(&[
        super::super::resolved_locale_id(&parsed).to_string(),
        kind,
        style,
    ]);
    finish_instance(vm, receiver, BRAND_LIST_FORMAT, &state)
}
fn close_list_iterator(vm: &mut Vm, host: Host<'_>, iterator: Value) {
    let return_atom = crate::atom::Atom::RETURN;
    if let Ok(method) = crate::vm::get_property(vm, host, iterator, return_atom)
        && crate::vm::is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
}
fn collect_list(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Vec<String>> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    if value.is_null() {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    if value.is_string() {
        let text = to_text(vm, host, value)?;
        return Ok(text.chars().map(|ch| ch.to_string()).collect());
    }
    if value.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    let method = crate::vm::get_property(vm, host, value, Atom::from_symbol(SYMBOL_ITERATOR))?;
    if !crate::vm::is_callable(vm, method) {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    let mut out = Vec::new();
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let iterator = vm.call_value(method, value, &[], host)?;
        vm.root_temp(iterator);
        if iterator.as_object().is_none() {
            return Err(err(ErrorKind::TypeError, "iterator is not an object"));
        }
        let next_atom = crate::atom::Atom::NEXT;
        let done_atom = crate::atom::Atom::DONE;
        let value_atom = crate::atom::Atom::VALUE;
        loop {
            let next = crate::vm::get_property(vm, host, iterator, next_atom)?;
            if !crate::vm::is_callable(vm, next) {
                return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
            }
            let result = vm.call_value(next, iterator, &[], host)?;
            if result.as_object().is_none() {
                return Err(err(
                    ErrorKind::TypeError,
                    "iterator result is not an object",
                ));
            }
            let done = crate::vm::get_property(vm, host, result, done_atom)?;
            if crate::builtins::to_bool(vm, done) {
                break;
            }
            let item = crate::vm::get_property(vm, host, result, value_atom)?;
            if !item.is_string() {
                close_list_iterator(vm, host, iterator);
                return Err(err(ErrorKind::TypeError, "list element must be a string"));
            }
            out.push(to_text(vm, host, item)?);
        }
        Ok(())
    })?;
    Ok(out)
}
pub(in super::super) fn list_parts(
    parts: &[String],
    kind: &str,
    style: &str,
    locale: &str,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if parts.is_empty() {
        return out;
    }
    if parts.len() == 1 {
        out.push(("element".to_owned(), parts[0].clone()));
        return out;
    }
    let language = locale.split('-').next().unwrap_or("en");
    let spanish_unit = language == "es" && kind == "unit";
    let (middle, last) = if parts.len() == 2 {
        let pair = if spanish_unit && style != "narrow" {
            " y "
        } else {
            match (kind, style) {
                ("conjunction", "short") => " & ",
                ("conjunction", "narrow") => ", ",
                ("conjunction", _) => " and ",
                ("disjunction", _) => " or ",
                (_, "narrow") => " ",
                _ => ", ",
            }
        };
        (pair, pair)
    } else if spanish_unit && style != "narrow" {
        (", ", if style == "long" { " y " } else { ", " })
    } else {
        match (kind, style) {
            ("conjunction", "short") => (", ", ", & "),
            ("conjunction", "narrow") => (", ", ", "),
            ("conjunction", _) => (", ", ", and "),
            ("disjunction", _) => (", ", ", or "),
            (_, "narrow") => (" ", " "),
            _ => (", ", ", "),
        }
    };
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            let separator = if index == parts.len() - 1 {
                last
            } else {
                middle
            };
            out.push(("literal".to_owned(), separator.to_owned()));
        }
        out.push(("element".to_owned(), part.clone()));
    }
    out
}
fn list_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_LIST_FORMAT)?;
    let fields = split_state(&state);
    let parts = collect_list(vm, host, arg(args, 0))?;
    let rendered = list_parts(
        &parts,
        fields.get(1).map(String::as_str).unwrap_or("conjunction"),
        fields.get(2).map(String::as_str).unwrap_or("long"),
        fields.first().map(String::as_str).unwrap_or("en"),
    );
    let text: String = rendered.iter().map(|(_, v)| v.as_str()).collect();
    Ok(sval(vm, &text))
}
fn list_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_LIST_FORMAT)?;
    let fields = split_state(&state);
    let parts = collect_list(vm, host, arg(args, 0))?;
    let rendered = list_parts(
        &parts,
        fields.get(1).map(String::as_str).unwrap_or("conjunction"),
        fields.get(2).map(String::as_str).unwrap_or("long"),
        fields.first().map(String::as_str).unwrap_or("en"),
    );
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(rendered.len());
        for (kind, text) in rendered {
            let id = new_object(vm, object_proto(vm));
            let object = Value::from_object(id);
            vm.root_temp(object);
            let kind_value = sval(vm, &kind);
            vm.root_temp(kind_value);
            set_data_prop(vm, object, "type", kind_value)?;
            let text_value = sval(vm, &text);
            vm.root_temp(text_value);
            set_data_prop(vm, object, "value", text_value)?;
            values.push(object);
        }
        make_array_owned(vm, values)
    })
}
fn list_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let (_, state) = brand_state(vm, host, this, BRAND_LIST_FORMAT)?;
    let fields = split_state(&state);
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
            fields.first().map(String::as_str).unwrap_or("en"),
        )?;
        put(
            vm,
            "type",
            fields.get(1).map(String::as_str).unwrap_or("conjunction"),
        )?;
        put(
            vm,
            "style",
            fields.get(2).map(String::as_str).unwrap_or("long"),
        )?;
        Ok(object)
    })
}
pub(in super::super) fn install_list_format(vm: &mut Vm, intl: Value) {
    let proto = crate::builtins::alloc_proto(vm, object_proto(vm));
    vm.root_temp(Value::from_object(proto));
    let ctor = install_constructor(vm, intl, "ListFormat", list_format_ctor, proto, 0);
    super::super::define_proto_constructor(vm, proto, ctor);
    let pv = Value::from_object(proto);
    add_method(vm, pv, "format", list_format_call, 1);
    add_method(vm, pv, "formatToParts", list_format_to_parts, 1);
    add_method(vm, pv, "resolvedOptions", list_resolved, 0);
    add_method(
        vm,
        ctor,
        "supportedLocalesOf",
        supported_locales_of_common,
        1,
    );
    super::super::define_to_string_tag(vm, proto, "Intl.ListFormat");
}
