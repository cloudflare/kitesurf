// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The remaining functions on the constructor. All of them work for any constructor that
//! follows the capability protocol, so they go through one instead of making a promise.

use crate::builtins::{R, arg, err, fresh_object, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, caught_value, define_data_property};

use super::protocol;

fn check_receiver(this: Value, method: &str) -> R<()> {
    if this.is_object() {
        return Ok(());
    }
    let message = format!("{method} called on non-object");
    Err(err(ErrorKind::TypeError, &message))
}

pub(super) fn promise_resolve(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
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
fn rejected(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: Value, reason: Value) -> R<Value> {
    let capability = protocol::new_capability(vm, host, ctor)?;
    protocol::reject_target(vm, host, capability.target, reason)?;
    Ok(capability.promise)
}

pub(super) fn promise_reject(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    check_receiver(this, "PromiseReject")?;
    with_roots(vm, |vm| {
        let reason = arg(args, 0);
        vm.root_temp(this);
        vm.root_temp(reason);
        rejected(vm, host, this, reason)
    })
}

pub(super) fn promise_with_resolvers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    check_receiver(this, "Promise.withResolvers")?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let capability = protocol::new_capability(vm, host, this)?;
        let (resolve, reject) = protocol::capability_functions(vm, &capability);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let result = Value::from_object(id);
        vm.root_temp(result);
        let promise = capability.promise;
        for (name, value) in [
            ("promise", promise),
            ("resolve", resolve),
            ("reject", reject),
        ] {
            let atom = vm.atoms.intern(name);
            define_data_property(vm, host, id, atom, value, PropertyFlags::DEFAULT)?;
        }
        Ok(result)
    })
}

/// A promise of the same constructor is returned as it is. Test262 requires that, although
/// V8 13.6 still wraps the promise in a new one.
pub(super) fn promise_try(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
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

pub(super) fn species(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(this)
}
