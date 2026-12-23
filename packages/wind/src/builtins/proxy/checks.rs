// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the answer of a trap must not contradict. Few targets have a property that restricts any
//! answer, so each check first rules that out with a single lookup.

use super::super::reflect::{desc_is_accessor, object_get_own_descriptor, object_is_extensible};
use super::{key_text, quoted_value, same_value, type_error};
use crate::atom::Atom;
use crate::builtins::{Host, R, with_roots};
use crate::host::PropDesc;
use crate::value::Value;
use crate::vm::Vm;
use crate::vm::plain_object::allows_any_answer;

/// Reads the property of `target` if it is one that cannot be changed. The caller needs `used`
/// afterwards, and by then nothing else may keep it alive.
fn fixed_property(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    atom: Atom,
    used: Value,
) -> R<Option<PropDesc>> {
    let found = with_roots(vm, |vm| {
        vm.root_temp(used);
        object_get_own_descriptor(vm, host, target, atom)
    })?;
    Ok(found.filter(|desc| !desc.configurable.unwrap_or(false)))
}

/// A property that cannot be changed has to keep its value.
/// One that has no getter either is always undefined.
pub(crate) fn get(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, result: Value) -> R<()> {
    if allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let Some(desc) = fixed_property(vm, host, target, atom, result)? else {
        return Ok(());
    };
    let accessor = desc_is_accessor(&desc);
    let expected = desc.value.unwrap_or(Value::UNDEFINED);
    let violated = if accessor {
        desc.get.unwrap_or(Value::UNDEFINED).is_undefined() && !result.is_undefined()
    } else {
        !desc.writable.unwrap_or(true) && !same_value(vm, result, expected)
    };
    if !violated {
        return Ok(());
    }
    let name = key_text(vm, atom);
    let got = quoted_value(vm, result);
    let message = if accessor {
        format!(
            "'get' on proxy: property {name} is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined' (got {got})"
        )
    } else {
        format!(
            "'get' on proxy: property {name} is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value (expected {} but got {got})",
            quoted_value(vm, expected)
        )
    };
    Err(type_error(&message))
}

/// Checks a trap that reports success. It must not claim to have changed a property that
/// cannot be changed.
pub(crate) fn set(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, value: Value) -> R<()> {
    if allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let Some(desc) = fixed_property(vm, host, target, atom, value)? else {
        return Ok(());
    };
    let accessor = desc_is_accessor(&desc);
    let violated = if accessor {
        desc.set.unwrap_or(Value::UNDEFINED).is_undefined()
    } else {
        !desc.writable.unwrap_or(true)
            && !same_value(vm, value, desc.value.unwrap_or(Value::UNDEFINED))
    };
    if !violated {
        return Ok(());
    }
    let kind = if accessor {
        "accessor property without a setter"
    } else {
        "data property with a different value"
    };
    Err(type_error(&format!(
        "'set' on proxy: trap returned truish for property {} which exists in the proxy target as a non-configurable and non-writable {kind}",
        key_text(vm, atom)
    )))
}

/// A trap must not hide a property that cannot be deleted, nor one of an object that cannot get
/// any more. It may claim to have a property that the target lacks.
pub(crate) fn has(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, present: bool) -> R<()> {
    if present {
        return Ok(());
    }
    let id = target.as_object();
    let grows = id.is_some_and(|id| vm.heap.header(id).is_extensible());
    if grows && allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let Some(desc) = object_get_own_descriptor(vm, host, target, atom)? else {
        return Ok(());
    };
    let reason = if !desc.configurable.unwrap_or(false) {
        "which exists in the proxy target as non-configurable"
    } else if !object_is_extensible(vm, host, target)? {
        "but the proxy target is not extensible"
    } else {
        return Ok(());
    };
    Err(type_error(&format!(
        "'has' on proxy: trap returned falsish for property {} {reason}",
        key_text(vm, atom)
    )))
}
