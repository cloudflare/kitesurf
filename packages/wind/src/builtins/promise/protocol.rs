// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Species, capabilities and calls to `then`. Pages can replace all three, so each has a
//! general path, and a check that lets a plain promise skip it without a visible difference.

use crate::atom::Atom;
use crate::builtins::object::own_entry;
use crate::builtins::reflect::object_get;
use crate::builtins::symbol::SYMBOL_SPECIES;
use crate::builtins::{Host, R, err, sval};
use crate::error::ErrorKind;
use crate::heap::{NativeSlots, ObjectKind, Phase, ReactionTarget};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_property, is_callable, lookup_data, value_is_constructor};

use super::{functions, reactions, state};

pub(super) struct Capability {
    pub(super) promise: Value,
    pub(super) target: ReactionTarget,
}

#[inline]
pub(super) fn object_value(id: Option<ObjectId>) -> Value {
    id.map_or(Value::UNDEFINED, Value::from_object)
}

#[optimize(size)]
fn holds(vm: &Vm, owner: ObjectId, atom: Atom, expected: Option<ObjectId>) -> bool {
    expected.is_some()
        && own_entry(vm, owner, atom).is_some_and(|entry| entry.value.as_object() == expected)
}

/// Whether `then`, `constructor` and the species getter are the ones the realm installed.
/// Writes to both owners bump the prototype epoch, so one answer lasts until it changes.
#[inline]
fn protocol_is_intact(vm: &mut Vm) -> bool {
    let (Some(ctor), Some(proto)) = (vm.intrinsics.promise.ctor, vm.intrinsics.promise.proto)
    else {
        return false;
    };
    let checked = (vm.heap.shapes.global_proto_epoch(), proto);
    if vm.intact_promise_protocol == Some(checked) {
        return true;
    }
    protocol_is_intact_slow(vm, ctor, proto, checked)
}

#[inline(never)]
#[optimize(size)]
fn protocol_is_intact_slow(
    vm: &mut Vm,
    ctor: ObjectId,
    proto: ObjectId,
    checked: (u64, ObjectId),
) -> bool {
    let species = Atom::from_symbol(SYMBOL_SPECIES);
    let intact = holds(vm, proto, vm.atom_constructor, Some(ctor))
        && holds(vm, proto, vm.atom_then, vm.intrinsics.promise.then)
        && holds(vm, ctor, species, vm.intrinsics.promise.species);
    if intact {
        vm.intact_promise_protocol = Some(checked);
    }
    intact
}

/// A promise without properties of its own on the original prototype. Looking up `then`,
/// `constructor` or its species would run no page code and find the originals.
#[inline]
pub(super) fn is_plain(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Promise
        && header.shape == ShapeId::EMPTY
        && header.proto == vm.intrinsics.promise.proto
        && protocol_is_intact(vm)
}

#[inline]
pub(super) fn plain_then(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    if !is_plain(vm, id) {
        return None;
    }
    Some(object_value(vm.intrinsics.promise.then))
}

#[inline]
pub(super) fn is_intrinsic_ctor(vm: &Vm, ctor: Value) -> bool {
    let Some(id) = ctor.as_object() else {
        return false;
    };
    vm.intrinsics.promise.ctor == Some(id)
}

#[optimize(size)]
pub(super) fn species_constructor(vm: &mut Vm, host: Host<'_>, object: Value) -> R<Value> {
    let default = object_value(vm.intrinsics.promise.ctor);
    if let Some(id) = object.as_object()
        && is_plain(vm, id)
    {
        return Ok(default);
    }
    let ctor = get_shared(vm, host, object, vm.atom_constructor)?;
    if ctor.is_undefined() {
        return Ok(default);
    }
    if !ctor.is_object() {
        return Err(err(ErrorKind::TypeError, "constructor is not an object"));
    }
    vm.root_temp(ctor);
    let species = get_property(vm, host, ctor, Atom::from_symbol(SYMBOL_SPECIES))?;
    if species.is_nullish() {
        return Ok(default);
    }
    if !value_is_constructor(vm, species) {
        return Err(err(ErrorKind::TypeError, "species is not a constructor"));
    }
    vm.root_temp(species);
    Ok(species)
}

/// `NewPromiseCapability`. What it returns is rooted in the frame that the caller opened,
/// which must already hold `ctor`.
pub(super) fn new_capability(vm: &mut Vm, host: Host<'_>, ctor: Value) -> R<Capability> {
    if is_intrinsic_ctor(vm, ctor) {
        let id = state::new_promise(vm);
        let promise = Value::from_object(id);
        vm.root_temp(promise);
        let target = ReactionTarget::Promise(id);
        return Ok(Capability { promise, target });
    }
    if !value_is_constructor(vm, ctor) {
        let message = "Promise capability constructor must be a constructor";
        return Err(err(ErrorKind::TypeError, message));
    }
    let empty = NativeSlots::Executor {
        resolve: Value::UNDEFINED,
        reject: Value::UNDEFINED,
    };
    let executor = functions::alloc(vm, empty, 2);
    vm.root_temp(executor);
    let promise = vm.construct_value(host, ctor, &[executor])?;
    vm.root_temp(promise);
    let slots = executor.as_object().and_then(|id| functions::slots(vm, id));
    let (resolve, reject) = match slots {
        Some(NativeSlots::Executor { resolve, reject })
            if is_callable(vm, resolve) && is_callable(vm, reject) =>
        {
            (resolve, reject)
        }
        _ => {
            let message = "Promise capability resolve/reject is not callable";
            return Err(err(ErrorKind::TypeError, message));
        }
    };
    vm.root_temp(resolve);
    vm.root_temp(reject);
    let target = ReactionTarget::functions(resolve, reject);
    Ok(Capability { promise, target })
}

/// The functions that settle a capability, for callers that hand them on. A plain promise
/// gets them only now; its `target` must not be used afterwards.
#[optimize(size)]
pub(super) fn capability_functions(vm: &mut Vm, capability: &Capability) -> (Value, Value) {
    match capability.target {
        ReactionTarget::Nothing => (Value::UNDEFINED, Value::UNDEFINED),
        ReactionTarget::Promise(promise) => state::resolving_functions(vm, promise),
        ReactionTarget::Functions { resolve, reject } => {
            (Value::from_object(resolve), Value::from_object(reject))
        }
    }
}

pub(super) fn settle_target(
    vm: &mut Vm,
    host: Host<'_>,
    target: ReactionTarget,
    outcome: Result<Value, Value>,
) -> R<()> {
    match (target, outcome) {
        (ReactionTarget::Nothing, _) => {}
        (ReactionTarget::Promise(promise), Ok(value)) => {
            state::resolve_promise(vm, host, promise, value)
        }
        (ReactionTarget::Promise(promise), Err(reason)) => {
            state::reject_promise(vm, host, promise, reason)
        }
        (ReactionTarget::Functions { resolve, reject }, outcome) => {
            let (callee, value) = match outcome {
                Ok(value) => (resolve, value),
                Err(reason) => (reject, reason),
            };
            vm.call_value(Value::from_object(callee), Value::UNDEFINED, &[value], host)?;
        }
    }
    Ok(())
}

/// Reads `then` or `constructor`. A host promise inherits from the prototype of this realm,
/// but the host would answer with its own functions, which know nothing of this realm.
#[optimize(size)]
fn get_shared(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom) -> R<Value> {
    let mut holder = target;
    while let Some(id) = holder.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Host
    {
        let handle = vm.heap.header(id).host_handle();
        let name = vm.atoms.resolve(atom).unwrap_or("").to_owned();
        let key = sval(vm, &name);
        if let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? {
            return match desc.get {
                Some(getter) if is_callable(vm, getter) => vm.call_value(getter, target, &[], host),
                _ => Ok(desc.value.unwrap_or_default()),
            };
        }
        let Some(proto) = host.host_get_proto(vm, handle)? else {
            return Ok(Value::UNDEFINED);
        };
        holder = Value::from_object(proto);
    }
    if holder == target {
        return get_property(vm, host, target, atom);
    }
    object_get(vm, host, holder, atom, target)
}

/// Most objects that settle a promise have no `then`, such as the results of an iterator. For
/// their prototypes a cache knows that. It gives no answer where finding out runs other code.
pub(super) fn get_then(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Value> {
    if let Some(id) = target.as_object()
        && let Some(then) = lookup_data(vm, id, vm.atom_then)
    {
        return Ok(then);
    }
    get_shared(vm, host, target, vm.atom_then)
}

/// `PromiseResolve`. The caller has opened a root frame that holds both values.
/// The result stays rooted in it.
pub(super) fn promise_resolve(vm: &mut Vm, host: Host<'_>, ctor: Value, value: Value) -> R<Value> {
    if !value.is_object() && is_intrinsic_ctor(vm, ctor) {
        let id =
            state::alloc_promise_with(vm, vm.intrinsics.promise.proto, Phase::Fulfilled(value));
        let promise = Value::from_object(id);
        vm.root_temp(promise);
        return Ok(promise);
    }
    if let Some(id) = state::promise_id(vm, value) {
        let same = if is_plain(vm, id) {
            is_intrinsic_ctor(vm, ctor)
        } else {
            get_property(vm, host, value, vm.atom_constructor)? == ctor
        };
        if same {
            return Ok(value);
        }
    }
    let capability = new_capability(vm, host, ctor)?;
    settle_target(vm, host, capability.target, Ok(value))?;
    Ok(capability.promise)
}

/// `Invoke(target, "then", args)`. The caller has opened a root frame that holds
/// `target` and `args`.
pub(super) fn invoke_then(vm: &mut Vm, host: Host<'_>, target: Value, args: &[Value]) -> R<Value> {
    if let Some(id) = target.as_object()
        && is_plain(vm, id)
    {
        return reactions::then_plain(vm, host, id, args);
    }
    let then = get_then(vm, host, target)?;
    if !is_callable(vm, then) {
        return Err(err(ErrorKind::TypeError, "then is not callable"));
    }
    vm.call_value(then, target, args, host)
}
