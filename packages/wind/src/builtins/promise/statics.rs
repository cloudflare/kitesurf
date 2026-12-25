// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The remaining functions on the constructor. All of them work for any constructor that
//! follows the capability protocol, so they go through one instead of making a promise.

use crate::builtins::object::define_data;
use crate::builtins::{Host, R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::SlabClass;
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::{Vm, caught_value};

use super::{ordinary, protocol};

fn check_receiver(this: Value, method: &str) -> R<()> {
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
        return Value::from_object(super::state::new_fulfilled_promise_rooted(vm, first));
    }
    if let Some(id) = first.as_object() {
        if protocol::is_plain(vm, id) {
            return first;
        }
        if crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object()) {
            return Value::from_object(super::state::new_fulfilled_promise_rooted(vm, first));
        }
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
    if protocol::is_intrinsic_ctor(vm, this) {
        if !value.is_object() {
            return Ok(Value::from_object(super::state::new_fulfilled_promise(
                vm, value,
            )));
        }
        if let Some(id) = value.as_object() {
            if protocol::is_plain(vm, id) {
                return Ok(value);
            }
            if crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object()) {
                return Ok(Value::from_object(super::state::new_fulfilled_promise(
                    vm, value,
                )));
            }
        }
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
    with_roots(vm, |vm| {
        let reason = arg(args, 0);
        vm.root_temp(this);
        vm.root_temp(reason);
        rejected(vm, host, this, reason)
    })
}

#[optimize(size)]
pub(super) fn promise_with_resolvers(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    check_receiver(this, "Promise.withResolvers")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let capability = protocol::new_capability(vm, host, this)?;
        let (resolve, reject) = protocol::capability_functions(vm, &capability);
        let id = ordinary(vm, SlabClass::Class2, vm.intrinsics.object_proto);
        let result = Value::from_object(id);
        vm.root_temp(result);
        let promise = capability.promise;
        for (name, value) in [
            ("promise", promise),
            ("resolve", resolve),
            ("reject", reject),
        ] {
            let atom = vm.atoms.intern(name);
            define_data(vm, id, atom, value, PropertyFlags::DEFAULT)?;
        }
        Ok(result)
    })
}

/// A promise of the same constructor is returned as it is. Test262 requires that, although
/// V8 13.6 still wraps the promise in a new one.
#[optimize(size)]
pub(super) fn promise_try(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    check_receiver(this, "Promise.try")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let rest = args.get(1..).unwrap_or(&[]);
        match vm.call_value(arg(args, 0), Value::UNDEFINED, rest, host) {
            Ok(value) => {
                vm.root_temp(value);
                protocol::promise_resolve(vm, host, this, value)
            }
            Err(error) => {
                let reason = caught_value(vm, &error);
                vm.root_temp(reason);
                rejected(vm, host, this, reason)
            }
        }
    })
}

pub(super) fn species(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(this)
}
