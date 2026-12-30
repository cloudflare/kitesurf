// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that carry state, such as the pair an executor receives. A native function is
//! only a table entry, so these keep theirs in a heap record that dies with the function.

use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, Host, R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::heap::promise::{SHORTCUT_PROMISE_REJECT, SHORTCUT_PROMISE_RESOLVE};
use crate::heap::{
    ArenaMutFixed, FLAG_CALLABLE, FLAG_EXOTIC, NativeSlots, ObjHeader, ObjectKind, Reaction,
    ReactionTarget, SlabClass, header::FLAG_INLINE_RESOLVING, payload_index,
};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::ops::to_string_value_with_host;
use crate::vm::{Vm, is_callable, thrown_error};

use super::jobs::{Job, enqueue};
use super::{protocol, state};

/// All of these functions have the same two properties, so a shape that already has them
/// turns creating one into a single allocation. The caller roots what `slots` refers to.
pub(super) fn alloc(vm: &mut Vm, slots: NativeSlots, length: i32) -> Value {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::StatefulFunction);
    let index = vm.heap.native_slots.alloc_raw(slots);
    let mut header = ObjHeader::new(ObjectKind::NativeFn);
    header.payload = u64::from(index);
    header.proto = vm.intrinsics.function_proto;
    header.aux_u32 = vm.intrinsics.promise.function_index;
    header.flags |= FLAG_CALLABLE | FLAG_NON_CONSTRUCTIBLE | FLAG_EXOTIC;
    if let Some(shape) = vm.intrinsics.promise.function_shape {
        header.shape = shape;
    }
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    // Both slots are in the slab class this allocated, and the object is new, so the
    // capacity check and the write barrier of `set_inline` have nothing to do.
    vm.heap.set_inline_primitive(id, 0, Value::from_i32(length));
    vm.heap
        .set_inline_value(id, 1, Value::from_string(StringId::EMPTY));
    Value::from_object(id)
}

pub(crate) fn alloc_resolving_inline(vm: &mut Vm, promise: ObjectId, rejects: bool) -> Value {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::StatefulFunction);
    let shortcut = if rejects {
        SHORTCUT_PROMISE_REJECT
    } else {
        SHORTCUT_PROMISE_RESOLVE
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        if let Some(shape) = vm.intrinsics.promise.function_shape {
            let id = vm.heap.alloc_resolving_fn_fast(
                shape,
                vm.intrinsics.function_proto,
                vm.intrinsics.promise.function_index,
                promise,
                shortcut,
            );
            return Value::from_object(id);
        }
    }
    let mut header = ObjHeader::new(ObjectKind::NativeFn);
    if let Some(shape) = vm.intrinsics.promise.function_shape {
        header.shape = shape;
    }
    header.payload = u64::from(promise.raw()) | (u64::from(shortcut) << 32);
    header.proto = vm.intrinsics.function_proto;
    header.aux_u32 = vm.intrinsics.promise.function_index;
    header.flags |= FLAG_CALLABLE | FLAG_NON_CONSTRUCTIBLE | FLAG_INLINE_RESOLVING;
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.set_inline_primitive(id, 0, Value::from_i32(1));
    vm.heap
        .set_inline_value(id, 1, Value::from_string(StringId::EMPTY));
    Value::from_object(id)
}

pub(super) fn slots_index(vm: &Vm, function: ObjectId) -> Option<u32> {
    let header = vm.heap.header(function);
    let stateful = header.kind == ObjectKind::NativeFn && header.flags & FLAG_EXOTIC != 0;
    stateful.then(|| payload_index(&header))
}

pub(super) fn slots(vm: &Vm, function: ObjectId) -> Option<NativeSlots> {
    let index = slots_index(vm, function)?;
    vm.heap.native_slots.get_raw(index).copied()
}

/// What a resolving function holds, read without copying the whole record, which the
/// other variants make much larger than these three fields.
#[inline(always)]
fn resolving_slots(vm: &Vm, function: ObjectId) -> Option<(ObjectId, u32, bool)> {
    let &[payload, word] = vm.heap.cells.get(function.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 {
        return None;
    }
    if (word as u16) & FLAG_INLINE_RESOLVING != 0 {
        let promise = ObjectId::from_raw(payload as u32)?;
        let rejects = (payload >> 32) as u32 == SHORTCUT_PROMISE_REJECT;
        return Some((promise, 0, rejects));
    }
    if (word as u16) & FLAG_EXOTIC == 0 {
        return None;
    }
    match vm.heap.native_slots.get_raw(payload as u32)? {
        NativeSlots::Resolving {
            promise,
            uses,
            rejects,
        } => Some((*promise, *uses, *rejects)),
        _ => None,
    }
}

pub(super) fn slots_mut(vm: &mut Vm, function: ObjectId) -> Option<ArenaMutFixed<'_, NativeSlots>> {
    let index = slots_index(vm, function)?;
    vm.heap.native_slots.get_raw_mut_same_bytes(index)
}

/// Stands in the native table for every function above. `NativeFn::call` never reaches it,
/// because only the function object knows which record it belongs to.
pub(super) fn without_object(_vm: &mut Vm, _host: Host<'_>, _: Value, _: &[Value]) -> R<Value> {
    Err(err(ErrorKind::InternalError, "function has no state"))
}

/// Settles the promise of a resolving function, unless its pair was already used up.
#[inline(always)]
fn call_resolving(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
    uses: u32,
    rejects: bool,
    value: Value,
) -> R<Value> {
    if !rejects && uses == 0 && state::try_resolve_inline_fast(vm, host, promise, value) {
        return Ok(Value::UNDEFINED);
    }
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

/// Resolves an inline resolving function directly from `call_known_slot`.
/// Returns `Value::EMPTY` for `reject`, thenables, proxies, or getters to run the full path.
#[inline(never)]
pub(crate) fn call_resolving_shortcut(
    vm: &mut Vm,
    host: Host<'_>,
    arg_window: usize,
    value: Value,
    rejects: bool,
) -> u64 {
    let Some(callee) = vm.regs.get(arg_window).copied().and_then(Value::as_object) else {
        return Value::EMPTY.to_bits();
    };
    let Some(&[payload, word]) = vm.heap.cells.get(callee.raw() as usize + 1) else {
        return Value::EMPTY.to_bits();
    };
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64
        || (word as u16) & FLAG_INLINE_RESOLVING == 0
    {
        return Value::EMPTY.to_bits();
    }
    let Some(promise) = ObjectId::from_raw(payload as u32) else {
        return Value::EMPTY.to_bits();
    };
    if rejects {
        return if state::is_already_resolved_at_zero(vm, promise) {
            Value::UNDEFINED.to_bits()
        } else {
            Value::EMPTY.to_bits()
        };
    }
    if state::try_resolve_inline_fast(vm, host, promise, value) {
        Value::UNDEFINED.to_bits()
    } else {
        Value::EMPTY.to_bits()
    }
}

/// Resolves a `finally` pass-through wrapper without `call_value`, because `Outcome`
/// runs no script, allocates nothing, and cannot recurse.
#[inline]
pub(crate) fn try_outcome(vm: &Vm, handler: ObjectId) -> Option<Result<Value, Value>> {
    let &[payload, word] = vm.heap.cells.get(handler.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 || (word as u16) & FLAG_EXOTIC == 0 {
        return None;
    }
    match vm.heap.native_slots.get_raw(payload as u32)? {
        NativeSlots::Outcome { value, throws } => {
            Some(if *throws { Err(*value) } else { Ok(*value) })
        }
        _ => None,
    }
}

pub(crate) fn call(vm: &mut Vm, host: Host<'_>, function: ObjectId, args: &[Value]) -> R<Value> {
    if let Some(Ok(value)) = try_outcome(vm, function) {
        return Ok(value);
    }
    let resolving = resolving_slots(vm, function);
    let value = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(function));
        for &value in args {
            vm.root_temp(value);
        }
        if let Some((promise, uses, rejects)) = resolving {
            return call_resolving(vm, host, promise, uses, rejects, value);
        }
        let Some(slots) = slots(vm, function) else {
            return Err(err(ErrorKind::InternalError, "function has no state"));
        };
        match slots {
            // A resolving function returned above, so this arm is only here for the match.
            NativeSlots::Resolving {
                promise,
                uses,
                rejects,
            } => call_resolving(vm, host, promise, uses, rejects, value),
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
                let pass_on = alloc(
                    vm,
                    NativeSlots::Outcome {
                        value,
                        throws: rejected,
                    },
                    0,
                );
                vm.root_temp(pass_on);
                // A result that is no object makes `PromiseResolve(C, result)` a fresh
                // promise that is fulfilled at once, so subscribing to it is one job and
                // nothing else has to be allocated.
                if let Some(handler) = pass_on.as_object()
                    && !result.is_object()
                    && protocol::is_intrinsic_ctor(vm, ctor)
                    && protocol::protocol_is_intact(vm)
                {
                    let derived = state::new_promise(vm);
                    let derived_value = Value::from_object(derived);
                    vm.root_temp(derived_value);
                    let reaction = Reaction::Handlers {
                        on_fulfilled: Some(handler),
                        on_rejected: None,
                        target: ReactionTarget::Promise(derived),
                    };
                    enqueue(vm, host, Job::react(reaction, Ok(result)));
                    return Ok(derived_value);
                }
                let promise = protocol::promise_resolve(vm, host, ctor, result)?;
                vm.root_temp(promise);
                protocol::invoke_then(vm, host, promise, &[pass_on])
            }
            NativeSlots::Outcome { value, throws } => {
                if throws {
                    Err(thrown_error(vm, value))
                } else {
                    Ok(value)
                }
            }
            NativeSlots::ResolveUrl { referrer } => resolve_url(vm, host, referrer, value),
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

fn resolve_url(vm: &mut Vm, host: Host<'_>, referrer: Value, specifier: Value) -> R<Value> {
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
