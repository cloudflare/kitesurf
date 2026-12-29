// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Intl.ListFormat` formatting, parts, and resolved options.

use super::super::formatter::{choice, fields, locale_matcher};
use super::super::{
    BRAND_LIST_FORMAT, Field, Host, Receiver, ResolvedOptions, add_method,
    canonicalize_locale_list, finish_instance, install_intl_class, options_object_strict,
    requested_parts, with_receiver,
};
use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{R, arg, array_get, array_len, err, to_text, with_roots};
use crate::error::ErrorKind;
use crate::vm::Vm;

fn list_format_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_receiver(
        vm,
        host,
        this,
        list_format_ctor,
        "ListFormat",
        false,
        |vm, host, receiver| list_format_init(vm, host, receiver, args),
    )
}

fn list_format_init(vm: &mut Vm, host: Host<'_>, receiver: Receiver, args: &[Value]) -> R<Value> {
    let locales = canonicalize_locale_list(vm, host, arg(args, 0))?;
    let options = options_object_strict(vm, arg(args, 1))?;
    locale_matcher(vm, host, options)?;
    let parsed = requested_parts(&locales);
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
fn collect_array(vm: &mut Vm, id: ObjectId) -> R<Option<Parts>> {
        return Ok(None);
    let len = array_len(vm, id);
    for index in 0..len {
        let Some(item) = array_get(vm, id, index).as_string() else {
            return Ok(None);
        };
        strings.try_with_text(item, |text| out.push("element", text))?;
    Ok(Some(out))
    if value.is_undefined() {
    }
    if value.is_null() {
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    }
    if value.is_string() {
        let text = to_text(vm, host, value)?;
        for ch in text.chars() {
    }
        return Err(err(ErrorKind::TypeError, "value is not iterable"));
    if let Some(list) = collect_array(vm, id)? {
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
            let item = with_roots(vm, |vm| -> R<Option<Value>> {
                vm.root_temp(result);
                let done = crate::vm::get_property(vm, host, result, done_atom)?;
                if crate::builtins::to_bool(vm, done) {
                    return Ok(None);
                }
                let item = crate::vm::get_property(vm, host, result, value_atom)?;
                if !item.is_string() {
                    close_list_iterator(vm, host, iterator);
                    return Err(err(ErrorKind::TypeError, "list element must be a string"));
                }
                Ok(Some(item))
            })?;
            let Some(item) = item else {
                break;
            };
        }
        Ok(())
    })?;
    Ok(out)
}
    kind: &str,
    style: &str,
    locale: &str,
    let language = locale.split('-').next().unwrap_or("en");
    let spanish_unit = language == "es" && kind == "unit";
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
        if index > 0 {
        }
    }
    out
}
fn list_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
fn list_format_to_parts(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
}
#[rustfmt::skip]
const RESOLVED_FIELDS: &[Field] = &[
    Field::Text("locale", 0, "en"), Field::Text("type", 1, "conjunction"),
    Field::Text("style", 2, "long"),
];
fn list_resolved(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.fields(vm, &fields, RESOLVED_FIELDS)?;
        Ok(out.finish())
    })
}
#[inline(never)]
pub(in super::super) fn install_list_format(vm: &mut Vm, intl: Value) {
    install_intl_class(vm, intl, "ListFormat", list_format_ctor, 0, |vm, pv| {
        add_method(vm, pv, "format", list_format_call, 1);
        add_method(vm, pv, "formatToParts", list_format_to_parts, 1);
        add_method(vm, pv, "resolvedOptions", list_resolved, 0);
    });
}
