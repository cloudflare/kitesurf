// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that carry state, such as the pair an executor receives. A native function is
//! only a table entry, so these keep theirs in a heap record that dies with the function.

use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::heap::{
    ArenaMutFixed, FLAG_CALLABLE, FLAG_EXOTIC, NativeSlots, ObjHeader, ObjectKind, SlabClass,
    payload_index,
};
use crate::host::HostHooks;
use crate::value::{ObjectId, StringId, Value};
use crate::vm::ops::to_string_value_with_host;
use crate::vm::{Vm, is_callable, thrown_error};

use super::{combinators, protocol, state};

/// All of these functions have the same two properties, so a shape that already has them
/// turns creating one into a single allocation. The caller roots what `slots` refers to.
pub(super) fn alloc(vm: &mut Vm, slots: NativeSlots, length: i32) -> Value {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::StatefulFunction);
    let promise = vm.intrinsics.promise;
    let mut header = ObjHeader::new(ObjectKind::NativeFn);
    header.payload = u64::from(vm.heap.native_slots.alloc_raw(slots));
    header.proto = vm.intrinsics.function_proto;
    header.aux_u32 = promise.function_index;
    header.flags |= FLAG_CALLABLE | FLAG_NON_CONSTRUCTIBLE | FLAG_EXOTIC;
    if let Some(shape) = promise.function_shape {
        header.shape = shape;
    }
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.set_inline(id, 0, Value::from_i32(length));
    vm.heap
        .set_inline(id, 1, Value::from_string(StringId::EMPTY));
    Value::from_object(id)
}

fn slots_index(vm: &Vm, function: ObjectId) -> Option<u32> {
    let header = vm.heap.header(function);
    let stateful = header.kind == ObjectKind::NativeFn && header.flags & FLAG_EXOTIC != 0;
    stateful.then(|| payload_index(&header))
}

pub(super) fn slots(vm: &Vm, function: ObjectId) -> Option<NativeSlots> {
    let index = slots_index(vm, function)?;
    vm.heap.native_slots.get_raw(index).copied()
}

pub(super) fn slots_mut(vm: &mut Vm, function: ObjectId) -> Option<ArenaMutFixed<'_, NativeSlots>> {
    let index = slots_index(vm, function)?;
    vm.heap.native_slots.get_raw_mut_same_bytes(index)
}

/// Stands in the native table for every function above. `NativeFn::call` never reaches it,
/// because only the function object knows which record it belongs to.
pub(super) fn without_object(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(ErrorKind::InternalError, "function has no state"))
}

pub(crate) fn call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    function: ObjectId,
    args: &[Value],
) -> R<Value> {
    let Some(slots) = slots(vm, function) else {
        return Err(err(ErrorKind::InternalError, "function has no state"));
    };
    let value = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(function));
        for &value in args {
            vm.root_temp(value);
        }
        match slots {
            NativeSlots::Resolving {
                promise,
                uses,
                rejects,
            } => {
                if !state::use_resolving_functions(vm, promise, uses) {
                    return Ok(Value::UNDEFINED);
                }
                if rejects {
                    state::reject_promise(vm, host, promise, value);
                } else {
                    state::resolve_promise(vm, host, promise, value);
                }
                Ok(Value::UNDEFINED)
            }
            NativeSlots::Executor { resolve, reject } => {
                if !resolve.is_undefined() || !reject.is_undefined() {
                    let message = "Promise capability executor called twice";
                    return Err(err(ErrorKind::TypeError, message));
                }
                if let Some(mut slots) = slots_mut(vm, function) {
                    *slots = NativeSlots::Executor {
                        resolve: value,
                        reject: arg(args, 1),
                    };
                }
                Ok(Value::UNDEFINED)
            }
            NativeSlots::Finally {
                on_finally,
                ctor,
                rejected,
            } => {
                let result = vm.call_value(on_finally, Value::UNDEFINED, &[], host)?;
                vm.root_temp(result);
                let promise = protocol::promise_resolve(vm, host, ctor, result)?;
                vm.root_temp(promise);
                let outcome = NativeSlots::Outcome {
                    value,
                    throws: rejected,
                };
                let pass_on = alloc(vm, outcome, 0);
                vm.root_temp(pass_on);
                protocol::invoke_then(vm, host, promise, &[pass_on])
            }
            NativeSlots::Outcome {
                value,
                throws: false,
            } => Ok(value),
            NativeSlots::Outcome {
                value,
                throws: true,
            } => Err(thrown_error(vm, value)),
            NativeSlots::ResolveUrl { referrer } => resolve_url(vm, host, referrer, value),
            NativeSlots::Element {
                combinator,
                index,
                outcome,
            } => {
                combinators::settle_element(vm, host, combinator, index, outcome, value)?;
                Ok(Value::UNDEFINED)
            }
            NativeSlots::Combinator { .. } => {
                Err(err(ErrorKind::InternalError, "function has no state"))
            }
        }
    })
}

/// Creates the `import.meta.resolve` of the module at the URL `referrer`. A page can keep it and
/// call it at any time, so it asks the host of that call and not the loader of the module.
pub(crate) fn module_url_resolver(vm: &mut Vm, referrer: Value) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(referrer);
        let name = sval(vm, "resolve");
        vm.root_temp(name);
        let function = alloc(vm, NativeSlots::ResolveUrl { referrer }, 1);
        if let Some(id) = function.as_object() {
            vm.heap.set_inline(id, 1, name);
        }
        Ok(function)
    })
}

fn resolve_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    referrer: Value,
    specifier: Value,
) -> R<Value> {
    let specifier = to_string_value_with_host(vm, host, specifier)?;
    let text = |value: Value| {
        let id = value.as_string()?;
        Some(vm.heap.strings.to_rust_string_lossy(id))
    };
    let (specifier, referrer) = (text(specifier).unwrap_or_default(), text(referrer));
    let url = host
        .resolve_module(&specifier, referrer.as_deref(), None)
        .map_err(|message| err(ErrorKind::TypeError, &message))?;
    Ok(sval(vm, &url))
}

/// Creates the two wrappers that `finally` passes to `then`; both stay rooted.
/// Anything not callable is passed through as it is, for both outcomes.
pub(super) fn finally_handlers(vm: &mut Vm, on_finally: Value, ctor: Value) -> [Value; 2] {
    if !is_callable(vm, on_finally) {
        return [on_finally; 2];
    }
    [false, true].map(|rejected| {
        let slots = NativeSlots::Finally {
            on_finally,
            ctor,
            rejected,
        };
        let handler = alloc(vm, slots, 1);
        vm.root_temp(handler);
        handler
    })
}
