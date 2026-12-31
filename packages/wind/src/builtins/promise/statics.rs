// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The remaining functions on the constructor. All of them work for any constructor that
//! follows the capability protocol, so they go through one instead of making a promise.

use alloc::format;

use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

use super::protocol;

pub(super) fn check_receiver(this: Value, method: &str) -> R<()> {
    if this.is_object() {
        return Ok(());
    }
    Err(err(
        ErrorKind::TypeError,
        &format!("{method} called on non-object"),
    ))
}

/// `Promise.resolve` shortcut for the intrinsic constructor and a plain value.
/// Returns `Value::EMPTY` whenever the general resolve path is needed.
#[inline(always)]
pub(super) fn resolve_shortcut(vm: &mut Vm, this: Value, first: Value) -> Value {
    if !protocol::is_intrinsic_ctor(vm, this) {
        return Value::EMPTY;
    }
    if !first.is_object() {
        return Value::from_object(super::state::new_fulfilled_promise(vm, first));
    }
    let Some(id) = first.as_object() else {
        return Value::EMPTY;
    };
    if protocol::is_plain(vm, id) {
        return first;
    }
    if crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object()) {
        return Value::from_object(super::state::new_fulfilled_promise(vm, first));
    }
    Value::EMPTY
}

pub(super) fn promise_resolve(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    check_receiver(this, "PromiseResolve")?;
    let value = arg(args, 0);
    let shortcut = resolve_shortcut(vm, this, value);
    if !shortcut.is_empty() {
        return Ok(shortcut);
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(value);
        protocol::promise_resolve(vm, host, this, value)
    })
}

/// The caller has opened a root frame that holds `ctor` and `reason`.
/// The promise stays rooted in it.
#[optimize(size)]
fn rejected(vm: &mut Vm, host: Host<'_>, ctor: Value, reason: Value) -> R<Value> {
    let capability = protocol::new_capability(vm, host, ctor)?;
    protocol::settle_target(vm, host, capability.target, Err(reason))?;
    Ok(capability.promise)
}

pub(super) fn promise_reject(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    check_receiver(this, "PromiseReject")?;
    let reason = arg(args, 0);
    if protocol::is_intrinsic_ctor(vm, this) {
        let promise = super::state::new_rejected_promise_deferred(vm, reason);
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(promise));
        super::jobs::enqueue(vm, host, super::jobs::Job::report_rejection(promise));
        vm.exit_roots(base);
        return Ok(Value::from_object(promise));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(reason);
        rejected(vm, host, this, reason)
    })
}

pub(super) fn species(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(this)
}
