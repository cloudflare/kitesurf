// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Errors for a write or delete that an object refuses, in the words that V8 uses.

use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::atom::Atom;
use crate::builtins::describe::{source_text, value_text};
use crate::builtins::object::own_entry;
use crate::error::{ErrorKind, JsError, error_parts, error_wrap};
use crate::value::Value;

use super::Vm;

/// The error for a write to a property that `target` has or inherits and that takes no value.
pub(crate) fn read_only(vm: &Vm, target: Value, atom: Atom) -> JsError {
    let key = key_text(vm, atom);
    let text = owner_text(vm, target);
    if has_only_getter(vm, target, atom) {
        return error_parts(
            ErrorKind::TypeError,
            &[
                "Cannot set property ",
                key.as_str(),
                " of ",
                text.as_str(),
                " which has only a getter",
            ],
        );
    }
    let kind = type_name(vm, target);
    error_parts(
        ErrorKind::TypeError,
        &[
            "Cannot assign to read only property '",
            key.as_str(),
            "' of ",
            kind,
            " '",
            text.as_str(),
            "'",
        ],
    )
}

pub(crate) fn not_extensible(vm: &Vm, atom: Atom) -> JsError {
    let key = key_text(vm, atom);
    error_parts(
        ErrorKind::TypeError,
        &[
            "Cannot add property ",
            key.as_str(),
            ", object is not extensible",
        ],
    )
}

pub(crate) fn not_deletable(vm: &Vm, target: Value, atom: Atom) -> JsError {
    let is_proxy = target
        .as_object()
        .is_some_and(|id| super::property_cold::is_proxy_object(vm.heap.header(id)));
    if is_proxy {
        return refused_by_proxy(vm, "deleteProperty", atom);
    }
    let (key, text) = (key_text(vm, atom), owner_text(vm, target));
    error_parts(
        ErrorKind::TypeError,
        &[
            "Cannot delete property '",
            key.as_str(),
            "' of ",
            text.as_str(),
        ],
    )
}

pub(crate) fn refused_by_proxy(vm: &Vm, trap: &str, atom: Atom) -> JsError {
    let key = key_text(vm, atom);
    error_parts(
        ErrorKind::TypeError,
        &[
            "'",
            trap,
            "' on proxy: trap returned falsish for property '",
            key.as_str(),
            "'",
        ],
    )
}

/// The error for a new property on a string, number or other primitive.
pub(super) fn on_primitive(vm: &Vm, target: Value, atom: Atom) -> JsError {
    let (key, kind) = (key_text(vm, atom), type_name(vm, target));
    let text = value_text(vm, target);
    error_parts(
        ErrorKind::TypeError,
        &[
            "Cannot create property '",
            key.as_str(),
            "' on ",
            kind,
            " '",
            text.as_str(),
            "'",
        ],
    )
}

/// The error for a class that extends `heritage`, which cannot construct.
pub(super) fn not_a_base_class(vm: &Vm, heritage: Value) -> JsError {
    let text = owner_text(vm, heritage);
    error_wrap(
        ErrorKind::TypeError,
        "Class extends value ",
        &text,
        " is not a constructor or null",
    )
}

/// The error for a class whose base has the `prototype` that is no object.
pub(super) fn base_without_prototype(vm: &Vm, prototype: Value) -> JsError {
    let text = value_text(vm, prototype);
    error_wrap(
        ErrorKind::TypeError,
        "Class extends value does not have valid prototype property ",
        &text,
        "",
    )
}

fn key_text(vm: &Vm, atom: Atom) -> String {
    match atom.symbol_id() {
        Some(symbol) => value_text(vm, Value::from_symbol(symbol)),
        None => vm.atoms.resolve(atom).unwrap_or("").to_owned(),
    }
}

fn owner_text(vm: &Vm, target: Value) -> String {
    if target.as_object().is_some() && target.as_object() == vm.global_object {
        return "#<Window>".to_owned();
    }
    source_text(vm, target).unwrap_or_else(|| value_text(vm, target))
}

fn type_name(vm: &Vm, target: Value) -> &'static str {
    if target.is_string() {
        "string"
    } else if target.is_number() {
        "number"
    } else if target.is_bool() {
        "boolean"
    } else if target.is_symbol() {
        "symbol"
    } else if target.is_bigint() {
        "bigint"
    } else if super::property::is_callable(vm, target) {
        "function"
    } else {
        "object"
    }
}

/// Whether the first object of the chain that has the property defines it by a getter.
fn has_only_getter(vm: &Vm, target: Value, atom: Atom) -> bool {
    let mut current = target.as_object();
    while let Some(id) = current {
        if let Some(entry) = own_entry(vm, id, atom) {
            return entry.flags.is_accessor();
        }
        current = vm.heap.header(id).proto;
    }
    false
}

#[cfg(test)]
#[path = "property_errors_tests.rs"]
mod tests;
