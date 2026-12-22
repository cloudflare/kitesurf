// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the answer of a trap must not contradict. Few targets have a property that restricts any
//! answer, so each check first rules that out with a single lookup.

use super::super::reflect::{desc_is_accessor, object_get_own_descriptor, object_is_extensible};
use super::{same_value, type_error};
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
    let violated = if desc_is_accessor(&desc) {
        desc.get.unwrap_or(Value::UNDEFINED).is_undefined() && !result.is_undefined()
    } else {
        !desc.writable.unwrap_or(true)
            && !same_value(vm, result, desc.value.unwrap_or(Value::UNDEFINED))
    };
    if violated {
        return Err(type_error("proxy get invariant violated"));
    }
    Ok(())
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
    let violated = if desc_is_accessor(&desc) {
        desc.set.unwrap_or(Value::UNDEFINED).is_undefined()
    } else {
        !desc.writable.unwrap_or(true)
            && !same_value(vm, value, desc.value.unwrap_or(Value::UNDEFINED))
    };
    if violated {
        return Err(type_error("proxy set invariant violated"));
    }
    Ok(())
}

/// A trap must not hide a property that cannot be deleted, and must not invent one for an object
/// that cannot get any more. The latter cannot lose one without anybody noticing, either.
pub(crate) fn has(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom, present: bool) -> R<()> {
    let id = target.as_object();
    let grows = id.is_some_and(|id| vm.heap.header(id).is_extensible());
    if grows && allows_any_answer(vm, target, atom) {
        return Ok(());
    }
    let desc = object_get_own_descriptor(vm, host, target, atom)?;
    let violated = match desc {
        Some(desc) if !present => {
            !desc.configurable.unwrap_or(false) || !object_is_extensible(vm, host, target)?
        }
        None if present => !object_is_extensible(vm, host, target)?,
        _ => false,
    };
    if violated {
        return Err(type_error("proxy has invariant violated"));
    }
    Ok(())
}
