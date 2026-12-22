// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.ListFormat` formatting, parts, and resolved options.

use super::super::formatter::{choice, fields};
use super::super::parts::Parts;
use super::super::{
    BRAND_LIST_FORMAT, DEFAULT_LOCALE, Host, add_method, canonicalize_locale_list,
    canonicalize_tag, finish_instance, install_constructor, new_object, object_proto,
    options_object_strict, receiver_for_call, set_data_prop,
};
use super::supported_locales_of_common;
use crate::atom::Atom;
use crate::builtins::collections::array_fast_path_ok;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{R, arg, array_get, array_len, err, sval, to_text, with_roots};
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

fn list_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let receiver = receiver_for_call(vm, host, this, list_format_ctor, "ListFormat", false)?;
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    let _matcher = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    let kinds = &["conjunction", "disjunction", "unit"];
    let kind = choice(vm, host, options, "type", kinds)?;
    let style = choice(vm, host, options, "style", &["long", "short", "narrow"])?;
    let requested = locales.first().map_or(DEFAULT_LOCALE, String::as_str);
    let parsed = canonicalize_tag(requested).unwrap_or_default();
    let state = [
        super::super::resolved_locale_id(&parsed)
            .to_string()
            .as_str(),
        kind.unwrap_or("conjunction"),
        style.unwrap_or("long"),
    ]
    .join("\u{1f}");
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
/// Reads an array of strings that nothing in the page can observe. Such arrays are nearly all
/// lists, and the iterator protocol takes several calls and an object for each element.
fn collect_array(vm: &mut Vm, id: ObjectId) -> Option<Parts> {
    if vm.heap.kind_of(id) != ObjectKind::Array || !array_fast_path_ok(vm, id) {
        return None;
    }
    let mut out = Parts::default();
    for index in 0..array_len(vm, id) {
        let item = array_get(vm, id, index).as_string()?;
        let strings = &vm.heap.strings;
        strings.with_text(item, |text| out.push("element", text));
    }
    Some(out)
}
fn collect_list(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Parts> {
    let mut out = Parts::default();
    if value.is_undefined() {
        return Ok(out);
    }
    if value.is_null() {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    if value.is_string() {
        for ch in to_text(vm, host, value)?.chars() {
            out.push("element", ch.encode_utf8(&mut [0; 4]));
        }
        return Ok(out);
    }
    let Some(id) = value.as_object() else {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    };
    if let Some(list) = collect_array(vm, id) {
        return Ok(list);
    }
    let method = crate::vm::get_property(vm, host, value, Atom::from_symbol(SYMBOL_ITERATOR))?;
    if !crate::vm::is_callable(vm, method) {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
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
            out.push("element", &to_text(vm, host, item)?);
        }
        Ok(())
    })?;
    Ok(out)
}
/// The text before the elements in the middle of a list, and the text before the last one.
/// Two elements have only the latter, so both are the same for them.
fn list_separators(
    count: usize,
    kind: &str,
    style: &str,
    locale: &str,
) -> (&'static str, &'static str) {
    let language = locale.split('-').next().unwrap_or("en");
    let spanish_unit = language == "es" && kind == "unit";
    if count == 2 {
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
    }
}
#[inline(never)]
pub(in super::super) fn list_parts(list: &Parts, kind: &str, style: &str, locale: &str) -> Parts {
    let (middle, last) = list_separators(list.len(), kind, style, locale);
    let mut out = Parts::default();
    for (index, (_, element)) in list.iter().enumerate() {
        if index > 0 {
            let is_last = index == list.len() - 1;
            out.push("literal", if is_last { last } else { middle });
        }
        out.push("element", element);
    }
    out
}
fn formatted_list(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Parts> {
    let fields = fields(vm, host, this, BRAND_LIST_FORMAT)?;
    let list = collect_list(vm, host, arg(args, 0))?;
    let field = |index: usize| fields.get(index).map_or("", String::as_str);
    Ok(list_parts(&list, field(1), field(2), field(0)))
}
fn list_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = formatted_list(vm, host, this, args)?;
    Ok(parts.into_value(vm))
}
fn list_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    formatted_list(vm, host, this, args)?.to_array(vm)
}
fn list_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let fields = fields(vm, host, this, BRAND_LIST_FORMAT)?;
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
