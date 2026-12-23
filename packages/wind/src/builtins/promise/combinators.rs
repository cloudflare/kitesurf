// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `all`, `allSettled`, `any`, `race` and the keyed proposals. Page code can call an element
//! function at any time, even while the items are read, so the shared record is on the heap.

use crate::builtins::object::{Desc, define_data, define_own, key_kind, property_key_atom};
use crate::builtins::reflect::{object_get_own_descriptor, object_own_keys};
use crate::builtins::{R, arg, err, error, fresh_object, sval, with_roots};
use crate::error::ErrorKind;
use crate::heap::{
    CombinatorKind, ElementOutcome, ElementsKind, NativeSlots, ObjectKind, Reaction,
    ReactionTarget, SlabClass,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{
    NATIVE_WORK_PER_STEP, Vm, advance_builtin, caught_value, define_data_property, get_element,
    get_iterator, get_property, is_callable, protocol_step,
};

use super::jobs::{self, Job};
use super::{functions, protocol, state};

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

/// One call of a combinator. `record` is what its element functions share; `race` needs none,
/// because the first outcome settles the result and nothing has to be counted. The capability
/// functions exist only when page code can see them, and then settle in place of `target`.
#[derive(Clone, Copy)]
struct Combination {
    ctor: Value,
    resolve_method: Value,
    target: ReactionTarget,
    is_plain: bool,
    record: Option<(ObjectId, CombinatorKind)>,
}

/// The list starts as boxed values and keeps that form, because an unfilled place has to be
/// told apart from every value that an element can have.
fn new_list(vm: &mut Vm) -> ObjectId {
    let id = fresh_object(
        vm,
        ObjectKind::Array,
        SlabClass::Class0,
        ShapeId::DENSE_ARRAY,
        vm.intrinsics.array_proto,
    );
    let elements = ElementsKind::PackedValues(Vec::new());
    let mut header = vm.heap.header(id);
    header.elements = Some(vm.heap.alloc_elements(elements));
    vm.heap.set_header(id, &header);
    vm.root_temp(Value::from_object(id));
    id
}

fn with_items<T>(
    vm: &mut Vm,
    list: ObjectId,
    use_items: impl FnOnce(&mut Vec<Value>) -> T,
) -> Option<T> {
    let elements = vm.heap.elements_of(list)?;
    match &mut *vm.heap.elements.get_mut(elements)? {
        ElementsKind::PackedValues(items) => Some(use_items(items)),
        _ => None,
    }
}

fn append(vm: &mut Vm, list: ObjectId, value: Value) -> u32 {
    let index = with_items(vm, list, |items| {
        items.push(value);
        items.len() as u32 - 1
    });
    index.unwrap_or(0)
}

fn set_remaining(vm: &mut Vm, combinator: ObjectId, count: u32) {
    if let Some(mut slots) = functions::slots_mut(vm, combinator)
        && let NativeSlots::Combinator { remaining, .. } = &mut *slots
    {
        *remaining = count;
    }
}

fn new_record(vm: &mut Vm, kind: CombinatorKind, keyed: bool, target: ReactionTarget) -> ObjectId {
    let values = new_list(vm);
    let keys = keyed.then(|| new_list(vm));
    let slots = NativeSlots::Combinator {
        kind,
        values,
        keys,
        remaining: 1,
        target,
    };
    let record = functions::alloc(vm, slots, 0);
    vm.root_temp(record);
    record.as_object().unwrap_or(values)
}

fn settled_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    fulfilled: bool,
) -> R<Value> {
    let (status, key) = if fulfilled {
        ("fulfilled", "value")
    } else {
        ("rejected", "reason")
    };
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class1,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let entry = Value::from_object(id);
    vm.root_temp(entry);
    let status = sval(vm, status);
    for (name, value) in [("status", status), (key, value)] {
        let atom = vm.atoms.intern(name);
        define_data_property(vm, host, id, atom, value, PropertyFlags::DEFAULT)?;
    }
    Ok(entry)
}

fn aggregate_error(vm: &mut Vm, errors: Value) -> R<Value> {
    let proto = vm.intrinsics.promise.aggregate_error_proto;
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class2,
        ShapeId::EMPTY,
        proto.or(vm.intrinsics.error_proto),
    );
    let error = Value::from_object(id);
    vm.root_temp(error);
    error::stack::capture(vm, id);
    let message = sval(vm, "All promises were rejected");
    vm.root_temp(message);
    if let Some(text) = message.as_string() {
        error::stack::set_message(vm, id, text);
    }
    for (name, value) in [("message", message), ("errors", errors)] {
        let atom = vm.atoms.intern(name);
        define_data(vm, id, atom, value, HIDDEN)?;
    }
    Ok(error)
}

fn keyed_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    keys: ObjectId,
    values: ObjectId,
) -> R<Value> {
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        None,
    );
    let result = Value::from_object(id);
    vm.root_temp(result);
    let [keys, values] = [keys, values].map(|list| with_items(vm, list, |items| items.clone()));
    for (key, value) in keys.into_iter().flatten().zip(values.into_iter().flatten()) {
        let key = key_kind(vm, host, key)?;
        let desc = Desc::data(value, PropertyFlags::DEFAULT);
        define_own(vm, host, id, key, &desc)?;
    }
    Ok(result)
}

/// Counts one finished element, or the end of the items, and settles the result after the
/// last one. The caller has opened a root frame that holds `combinator`.
fn count_down(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, combinator: ObjectId) -> R<()> {
    let Some(NativeSlots::Combinator {
        kind,
        values,
        keys,
        remaining,
        target,
    }) = functions::slots(vm, combinator)
    else {
        return Ok(());
    };
    let remaining = remaining.saturating_sub(1);
    set_remaining(vm, combinator, remaining);
    if remaining > 0 {
        return Ok(());
    }
    let list = Value::from_object(values);
    if kind == CombinatorKind::Any {
        let error = aggregate_error(vm, list)?;
        return protocol::reject_target(vm, host, target, error);
    }
    let result = match keys {
        Some(keys) => keyed_result(vm, host, keys, values)?,
        None => list,
    };
    protocol::resolve_target(vm, host, target, result)
}

/// Runs an element function. Each element counts once, whatever the thenable does with the
/// functions it got, and after the last one the list belongs to the page.
pub(super) fn settle_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    combinator: ObjectId,
    index: u32,
    outcome: ElementOutcome,
    value: Value,
) -> R<()> {
    let Some(NativeSlots::Combinator {
        values, remaining, ..
    }) = functions::slots(vm, combinator)
    else {
        return Ok(());
    };
    let place = with_items(vm, values, |items| items.get(index as usize).copied());
    let is_open = place.flatten().is_some_and(|place| place.is_empty());
    if remaining == 0 || !is_open {
        return Ok(());
    }
    let entry = match outcome {
        ElementOutcome::Value => value,
        ElementOutcome::Fulfilled => settled_entry(vm, host, value, true)?,
        ElementOutcome::Rejected => settled_entry(vm, host, value, false)?,
    };
    with_items(vm, values, |items| items[index as usize] = entry);
    count_down(vm, host, combinator)
}

/// Does for a promise of the engine what the element functions do for any other. Page code
/// cannot tell the difference, because it never gets to see the functions.
pub(super) fn finish_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    combinator: ObjectId,
    index: u32,
    outcome: Result<Value, Value>,
) {
    let Some(NativeSlots::Combinator { kind, target, .. }) = functions::slots(vm, combinator)
    else {
        return;
    };
    let result = match (kind, outcome) {
        (CombinatorKind::All, Err(reason)) => protocol::reject_target(vm, host, target, reason),
        (CombinatorKind::Any, Ok(value)) => protocol::resolve_target(vm, host, target, value),
        (CombinatorKind::All, Ok(value)) | (CombinatorKind::Any, Err(value)) => {
            settle_element(vm, host, combinator, index, ElementOutcome::Value, value)
        }
        (CombinatorKind::AllSettled, Ok(value)) => settle_element(
            vm,
            host,
            combinator,
            index,
            ElementOutcome::Fulfilled,
            value,
        ),
        (CombinatorKind::AllSettled, Err(reason)) => settle_element(
            vm,
            host,
            combinator,
            index,
            ElementOutcome::Rejected,
            reason,
        ),
    };
    // A reaction without a target drops the error of its handler, and so does this one. The
    // value behind the error would otherwise look like that of the next one.
    if result.is_err() {
        vm.clear_pending_thrown();
    }
}

/// Adds a place for the result of the next element.
/// From here on the combinator waits for one more.
fn add_place(vm: &mut Vm, combinator: ObjectId) -> u32 {
    let Some(NativeSlots::Combinator {
        values, remaining, ..
    }) = functions::slots(vm, combinator)
    else {
        return 0;
    };
    set_remaining(vm, combinator, remaining + 1);
    append(vm, values, Value::EMPTY)
}

/// Returns the capability functions, creating them for a plain promise only now. Once they
/// exist they settle the promise in place of its target, which keeps the single-use guard.
fn capability_functions(vm: &mut Vm, combination: &mut Combination) -> (Value, Value) {
    match combination.target {
        ReactionTarget::Functions { resolve, reject } => {
            (Value::from_object(resolve), Value::from_object(reject))
        }
        ReactionTarget::Promise(promise) => {
            let (resolve, reject) = state::resolving_functions(vm, promise);
            let target = ReactionTarget::functions(resolve, reject);
            combination.target = target;
            if let Some((combinator, _)) = combination.record
                && let Some(mut slots) = functions::slots_mut(vm, combinator)
                && let NativeSlots::Combinator { target, .. } = &mut *slots
            {
                *target = combination.target;
            }
            (resolve, reject)
        }
        ReactionTarget::Nothing => (Value::UNDEFINED, Value::UNDEFINED),
    }
}

fn element_function(
    vm: &mut Vm,
    combinator: ObjectId,
    index: u32,
    outcome: ElementOutcome,
) -> Value {
    let slots = NativeSlots::Element {
        combinator,
        index,
        outcome,
    };
    let function = functions::alloc(vm, slots, 1);
    vm.root_temp(function);
    function
}

/// Adds a place for the next element and creates the two functions its promise gets.
/// Both stay rooted in the frame of the caller.
fn element_functions(vm: &mut Vm, combination: &mut Combination) -> (Value, Value) {
    let Some((combinator, kind)) = combination.record else {
        return capability_functions(vm, combination);
    };
    let index = add_place(vm, combinator);
    match kind {
        CombinatorKind::All => {
            let (_, reject) = capability_functions(vm, combination);
            let on_fulfilled = element_function(vm, combinator, index, ElementOutcome::Value);
            (on_fulfilled, reject)
        }
        CombinatorKind::Any => {
            let (resolve, _) = capability_functions(vm, combination);
            let on_rejected = element_function(vm, combinator, index, ElementOutcome::Value);
            (resolve, on_rejected)
        }
        CombinatorKind::AllSettled => {
            let fulfilled = element_function(vm, combinator, index, ElementOutcome::Fulfilled);
            let rejected = element_function(vm, combinator, index, ElementOutcome::Rejected);
            (fulfilled, rejected)
        }
    }
}

/// Builds the reaction that holds one plain promise element. Only `race` settles the capability
/// directly; the other kinds store the value in their shared record.
fn plain_reaction(vm: &mut Vm, combination: &mut Combination) -> Reaction {
    match combination.record {
        Some((combinator, _)) => Reaction::Element {
            combinator,
            index: add_place(vm, combinator),
        },
        None => Reaction::Handlers {
            on_fulfilled: None,
            on_rejected: None,
            target: combination.target,
        },
    }
}

fn add_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    combination: &mut Combination,
    item: Value,
) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(item);
        let Combination {
            ctor,
            resolve_method,
            is_plain,
            ..
        } = *combination;
        let original = vm.intrinsics.promise.resolve;
        let plain_resolve = is_plain && resolve_method.as_object() == original;
        if plain_resolve && !item.is_object() && protocol::protocol_is_intact(vm) {
            let reaction = plain_reaction(vm, combination);
            jobs::enqueue(vm, host, Job::react(reaction, Ok(item)));
            return Ok(());
        }
        let promise = if plain_resolve {
            protocol::promise_resolve(vm, host, ctor, item)?
        } else {
            vm.call_value(resolve_method, ctor, &[item], host)?
        };
        vm.root_temp(promise);
        if is_plain
            && let Some(id) = promise.as_object()
            && protocol::plain_then(vm, id).is_some()
        {
            let reaction = plain_reaction(vm, combination);
            state::react_to(vm, host, id, reaction);
            return Ok(());
        }
        let (on_fulfilled, on_rejected) = element_functions(vm, combination);
        protocol::invoke_then(vm, host, promise, &[on_fulfilled, on_rejected])?;
        Ok(())
    })
}

/// Closes an iterator because of an error that matters more than what `return` does.
/// Whatever goes wrong here is dropped, as `IteratorClose` asks for a throw completion.
fn close_after_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) {
    let atom = vm.atoms.intern("return");
    if let Ok(method) = get_property(vm, host, iterator, atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
}

/// Fails with the reason instead of an error, because closing the iterator can run page code
/// and that would lose the value behind the error.
fn add_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    combination: &mut Combination,
    iterable: Value,
) -> Result<(), Value> {
    let (iterator, next) =
        get_iterator(vm, host, iterable).map_err(|error| caught_value(vm, &error))?;
    vm.root_temp(iterator);
    vm.root_temp(next);
    loop {
        let step = vm.charge_work(NATIVE_WORK_PER_STEP).and_then(|()| {
            Ok(match advance_builtin(vm, host, iterator, next)? {
                Some(Some(item)) => (item, false),
                Some(None) => (Value::UNDEFINED, true),
                None => protocol_step(vm, host, iterator, next)?,
            })
        });
        let (item, done) = step.map_err(|error| caught_value(vm, &error))?;
        if done {
            return Ok(());
        }
        if let Err(error) = add_item(vm, host, combination, item) {
            let reason = caught_value(vm, &error);
            vm.root_temp(reason);
            close_after_error(vm, host, iterator);
            return Err(reason);
        }
    }
}

fn add_properties(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    combination: &mut Combination,
    promises: Value,
) -> R<()> {
    if !promises.is_object() {
        return Err(err(ErrorKind::TypeError, "promises is not an object"));
    }
    let own_keys = object_own_keys(vm, host, promises)?;
    for &key in &own_keys {
        vm.root_temp(key);
    }
    for key in own_keys {
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        let atom = property_key_atom(vm, host, key)?;
        let desc = object_get_own_descriptor(vm, host, promises, atom)?;
        if desc.and_then(|desc| desc.enumerable) != Some(true) {
            continue;
        }
        let value = get_element(vm, host, promises, key)?;
        if let Some((record, _)) = combination.record
            && let Some(NativeSlots::Combinator {
                keys: Some(keys), ..
            }) = functions::slots(vm, record)
        {
            append(vm, keys, key);
        }
        add_item(vm, host, combination, value)?;
    }
    Ok(())
}

fn resolve_method(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: Value) -> R<Value> {
    let atom = vm.atoms.intern("resolve");
    let method = get_property(vm, host, ctor, atom)?;
    if !is_callable(vm, method) {
        return Err(err(ErrorKind::TypeError, "Promise resolve is not callable"));
    }
    vm.root_temp(method);
    Ok(method)
}

fn combine(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor: Value,
    items: Value,
    kind: Option<CombinatorKind>,
    keyed: bool,
) -> R<Value> {
    if !ctor.is_object() {
        let message = "Promise combinator called on non-object";
        return Err(err(ErrorKind::TypeError, message));
    }
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(items);
        let capability = protocol::new_capability(vm, host, ctor)?;
        let mut combination = Combination {
            ctor,
            resolve_method: Value::UNDEFINED,
            target: capability.target,
            is_plain: matches!(capability.target, ReactionTarget::Promise(_)),
            record: None,
        };
        let outcome = (|| -> Result<(), Value> {
            let method =
                resolve_method(vm, host, ctor).map_err(|error| caught_value(vm, &error))?;
            combination.resolve_method = method;
            if let Some(kind) = kind {
                let record = new_record(vm, kind, keyed, combination.target);
                combination.record = Some((record, kind));
            }
            if keyed {
                add_properties(vm, host, &mut combination, items)
                    .map_err(|error| caught_value(vm, &error))?;
            } else {
                add_iterable(vm, host, &mut combination, items)?;
            }
            let Some((record, _)) = combination.record else {
                return Ok(());
            };
            count_down(vm, host, record).map_err(|error| caught_value(vm, &error))
        })();
        if let Err(reason) = outcome {
            vm.root_temp(reason);
            protocol::reject_target(vm, host, combination.target, reason)?;
        }
        Ok(capability.promise)
    })
}

macro_rules! combinator {
    ($name:ident, $kind:expr, $keyed:expr) => {
        pub(super) fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> R<Value> {
            combine(vm, host, this, arg(args, 0), $kind, $keyed)
        }
    };
}

combinator!(promise_all, Some(CombinatorKind::All), false);
combinator!(promise_all_settled, Some(CombinatorKind::AllSettled), false);
combinator!(promise_any, Some(CombinatorKind::Any), false);
combinator!(promise_race, None, false);
combinator!(promise_all_keyed, Some(CombinatorKind::All), true);
combinator!(
    promise_all_settled_keyed,
    Some(CombinatorKind::AllSettled),
    true
);
