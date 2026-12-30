// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Promise`, its jobs, and the operations that `await` shares with it. A plain promise is
//! settled without resolving functions, which only page code and other constructors can see.

mod combinators;
mod functions;
mod jobs;
mod protocol;
mod reactions;
mod state;
mod statics;

pub(crate) use functions::{
    alloc_resolving_inline, call as call_stateful_function, call_resolving_shortcut,
    module_url_resolver, try_outcome,
};
pub use jobs::{Job, MicrotaskQueue, drain_microtasks, run_job};
pub(crate) use protocol::{is_plain as is_plain_promise, protocol_is_intact};
pub(crate) use reactions::{await_value, enqueue_reaction, resolve_intrinsic, wait_for};
pub(crate) use state::{
    new_promise, new_rejected_promise_deferred, new_resolved_promise, reject_from_executor,
    reject_promise, report_deferred_rejection, resolve_promise,
};

/// Answers a plain `Promise` shortcut call and returns `Value::EMPTY` to fall back.
/// Kept out-of-line so `extended_shortcut` adds no stack spills for other built-ins.
#[inline(never)]
pub(crate) fn call_shortcut(
    vm: &mut Vm,
    host: Host<'_>,
    kind: u32,
    this: Value,
    first: Value,
    second: Value,
) -> u64 {
    match kind {
        2 => statics::resolve_shortcut(vm, this, first).to_bits(),
        0 | 1 => reactions::then_shortcut(vm, host, this, first, second, kind == 1).to_bits(),
        _ => Value::EMPTY.to_bits(),
    }
}

/// `PromiseResolve(%Promise%, value)`, without reading the global `Promise`.
pub fn promise_resolve_intrinsic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, crate::error::JsError> {
    vm.with_rooted([value], |vm| reactions::resolve_intrinsic(vm, host, value))
}

/// `PromiseReject(%Promise%, reason)`, without reading the global `Promise`.
pub fn promise_reject_intrinsic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> Result<Value, crate::error::JsError> {
    let ctor = protocol::object_value(vm.intrinsics.promise.ctor);
    vm.with_rooted([reason], |vm| {
        let capability = protocol::new_capability(vm, host, ctor)?;
        protocol::settle_target(vm, host, capability.target, Err(reason))?;
        Ok(capability.promise)
    })
}

use crate::atom::Atom;
use crate::heap::{FLAG_CTOR, FLAG_IS_PROTO, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::{Intrinsics, PromiseIntrinsics};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

use super::meta::{define_method_native, MethodImpl};
use super::object::{define_accessor, define_data, get_global};
use super::symbol::{SYMBOL_SPECIES, SYMBOL_TO_STRING_TAG};
use super::{
    FLAG_NON_CONSTRUCTIBLE, Host, R, alloc_proto, arg, fresh_object, global_fn, sval, with_roots,
};

const METHOD: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

#[optimize(size)]
fn native_function(vm: &mut Vm, name: &str, func: NativeFnPtr, length: u32) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    define_method_native(vm, atom, name, MethodImpl::Direct(func), length)
}

#[inline(never)]
#[optimize(size)]
fn method(
    vm: &mut Vm,
    owner: ObjectId,
    name: &str,
    func: NativeFnPtr,
    len: u32,
) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    let native = define_method_native(vm, atom, name, MethodImpl::Direct(func), len)?;
    let _ = define_data(vm, owner, atom, Value::from_object(native), METHOD);
    Some(native)
}

/// The shape and native table entry that every function with state shares.
/// Creating one of them must not define properties, since each `new Promise` needs two.
#[optimize(size)]
fn prepare_stateful_functions(vm: &mut Vm, promise: &mut PromiseIntrinsics) {
    let mut shape = ShapeId::EMPTY;
    for atom in [Atom::LENGTH, Atom::NAME] {
        shape = vm
            .heap
            .shapes
            .transition_engine(shape, atom, PropertyFlags::CONFIGURABLE);
    }
    promise.function_shape = Some(shape);
    promise.function_index = vm.natives.len() as u32;
    let name = vm.atoms.intern("");
    vm.natives.push(crate::vm::NativeFn {
        name,
        func: functions::without_object,
        branded: None,
        has_state: true,
        magic: 0,
        magic_fn: None,
        roots_results: false,
    });
}

/// A fresh ordinary object with the slab class that its property count needs.
pub(super) fn ordinary(vm: &mut Vm, class: SlabClass, proto: Option<ObjectId>) -> ObjectId {
    fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto)
}

#[optimize(size)]
#[inline(never)]
fn install_ctor(vm: &mut Vm, proto: ObjectId) -> Option<ObjectId> {
    let ctor = native_function(vm, "Promise", state::promise_ctor, 1)?;
    let mut header = vm.heap.header(ctor);
    header.flags = (header.flags & !FLAG_NON_CONSTRUCTIBLE) | FLAG_CTOR | FLAG_IS_PROTO;
    vm.heap.set_header(ctor, &header);
    let prototype = vm.atom_prototype;
    let value = Value::from_object(proto);
    let _ = define_data(vm, ctor, prototype, value, PropertyFlags::NONE);
    let _ = define_data(
        vm,
        proto,
        vm.atom_constructor,
        Value::from_object(ctor),
        METHOD,
    );
    let atom = vm.atoms.intern("Promise");
    vm.declare_global(atom, Value::from_object(ctor), true);
    Some(ctor)
}

#[optimize(size)]
#[inline(never)]
fn install_statics(vm: &mut Vm, ctor: ObjectId, promise: &mut PromiseIntrinsics) {
    promise.resolve = method(vm, ctor, "resolve", statics::promise_resolve, 1);
    let methods: [(&str, NativeFnPtr, u32); 7] = [
        ("reject", statics::promise_reject, 1),
        ("all", combinators::promise_all, 1),
        ("allSettled", combinators::promise_all_settled, 1),
        ("any", combinators::promise_any, 1),
        ("race", combinators::promise_race, 1),
        ("withResolvers", combinators::promise_with_resolvers, 0),
        ("try", combinators::promise_try, 1),
    ];
    for (name, func, length) in methods {
        method(vm, ctor, name, func, length);
    }
    if vm.proposals {
        method(vm, ctor, "allKeyed", combinators::promise_all_keyed, 1);
        method(
            vm,
            ctor,
            "allSettledKeyed",
            combinators::promise_all_settled_keyed,
            1,
        );
    }
    promise.species = native_function(vm, "get [Symbol.species]", statics::species, 0);
    let key = Atom::from_symbol(SYMBOL_SPECIES);
    let getter = protocol::object_value(promise.species);
    let _ = define_accessor(vm, ctor, key, getter, Value::UNDEFINED, false, true);
}

#[optimize(size)]
#[inline(never)]
fn install_prototype(vm: &mut Vm, proto: ObjectId, promise: &mut PromiseIntrinsics) {
    promise.then = method(vm, proto, "then", reactions::promise_then, 2);
    method(vm, proto, "catch", reactions::promise_catch, 1);
    method(vm, proto, "finally", reactions::promise_finally, 1);
    let tag = sval(vm, "Promise");
    let key = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
    let _ = define_data(vm, proto, key, tag, PropertyFlags::CONFIGURABLE);
}

fn prelude_resolve(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(value);
        resolve_intrinsic(vm, host, value)
    })
}

fn prelude_capability(vm: &mut Vm, host: Host<'_>, _this: Value, _args: &[Value]) -> R<Value> {
    let ctor = protocol::object_value(vm.intrinsics.promise.ctor);
    combinators::promise_with_resolvers(vm, host, ctor, &[])
}

/// The async iteration that is still JavaScript works on these. They use the original
/// constructor, so a page that replaces `Promise` cannot get between the steps.
#[optimize(size)]
#[inline(never)]
fn install_prelude_helpers(vm: &mut Vm) {
    let helpers: [(&str, NativeFnPtr); 3] = [
        ("__ks_promise_resolve", prelude_resolve),
        ("__ks_promise_capability", prelude_capability),
        ("__ks_promise_then", reactions::react_for_prelude),
    ];
    for (name, func) in helpers {
        let atom = vm.atoms.intern(name);
        let helper = vm.register_native(atom, func);
        vm.declare_hidden(atom, helper);
    }
}

/// Installs `Promise`, its statics and prototype, and `queueMicrotask`.
#[optimize(size)]
#[inline(never)]
pub fn install_promise_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    combinators::capture_combinators(vm, &mut host);
    global_fn(vm, "queueMicrotask", jobs::queue_microtask);
    install_prelude_helpers(vm);
    let prototype = vm.atom_prototype;
    let ctor = get_global(vm, "AggregateError").and_then(|ctor| {
        get_property(vm, &mut crate::DefaultHost, ctor, prototype)
            .ok()?
            .as_object()
    });
    let mut promise = PromiseIntrinsics {
        aggregate_error_proto: ctor,
        ..PromiseIntrinsics::default()
    };
    prepare_stateful_functions(vm, &mut promise);
    let proto = alloc_proto(vm, vm.intrinsics.object_proto);
    promise.proto = Some(proto);
    promise.ctor = install_ctor(vm, proto);
    if let Some(ctor) = promise.ctor {
        install_statics(vm, ctor, &mut promise);
    }
    install_prototype(vm, proto, &mut promise);
    vm.intrinsics.promise = promise;
    intrinsics.promise = promise;
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "promise_await_tests.rs"]
mod await_tests;

#[cfg(test)]
mod async_fn_tests;

#[cfg(test)]
mod collection_tests;

#[cfg(test)]
mod job_tests;

#[cfg(test)]
mod rejection_tests;

#[cfg(test)]
mod v8_cases;
