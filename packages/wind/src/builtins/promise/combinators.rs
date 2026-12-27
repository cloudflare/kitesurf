// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `all`, `allSettled`, `any`, `race` and the keyed proposals. Page code can call an element
//! function at any time, even while the items are read, so the shared record is on the heap.

use crate::atom::Atom;
use crate::builtins::object::{Desc, define_data, define_own, key_kind, property_key_atom};
use crate::builtins::reflect::{object_get_own_descriptor, object_own_keys};
use crate::builtins::{
    Host, MAX_ARRAY_MATERIALIZE_LEN, R, arg, err, error, fresh_object, sval, with_roots,
};
use crate::error::ErrorKind;
use crate::heap::{
    CombinatorKind, ElementOutcome, ElementsKind, NativeSlots, ObjHeader, ObjectKind, PromiseState,
    Reaction, ReactionTarget, SlabClass,
};
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::{
    NATIVE_WORK_PER_STEP, Vm, caught_value, get_element, get_iterator, get_property, is_callable,
    object_with, protocol_step,
};

use super::{functions, ordinary, protocol, state};

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const SETTLED_BATCH_INDEX: u32 = u32::MAX;

/// One call of a combinator. `record` is what its element functions share; `race` needs none,
/// because the first outcome settles the result and nothing has to be counted.
#[derive(Clone, Copy)]
struct Combination {
    ctor: Value,
    resolve_method: Value,
    resolve: Value,
    reject: Value,
    is_plain: bool,
    record: Option<(ObjectId, CombinatorKind)>,
}

/// The list starts as boxed values and keeps that form, because an unfilled place has to be
/// told apart from every value that an element can have.
#[optimize(size)]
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

#[optimize(size)]
fn new_list_with_len(vm: &mut Vm, len: usize) -> ObjectId {
    let id = fresh_object(
        vm,
        ObjectKind::Array,
        SlabClass::Class0,
        ShapeId::DENSE_ARRAY,
        vm.intrinsics.array_proto,
    );
    let mut vec = Vec::with_capacity(len);
    vec.resize(len, Value::EMPTY);
    let elements = ElementsKind::PackedValues(vec);
    let mut header = vm.heap.header(id);
    header.elements = Some(vm.heap.alloc_elements(elements));
    vm.heap.set_header(id, &header);
    vm.root_temp(Value::from_object(id));
    id
}

fn append(vm: &mut Vm, list: ObjectId, value: Value) -> u32 {
    let Some(elements) = vm.heap.elements_of(list) else {
        return 0;
    };
    let index = vm.heap.elements.len(elements);
    vm.heap.elements.push(elements, value);
    index
}

#[optimize(size)]
fn settled_entry(vm: &mut Vm, value: Value, fulfilled: bool) -> Value {
    let (status, key) = if fulfilled {
        ("fulfilled", Atom::VALUE)
    } else {
        ("rejected", vm.atoms.intern("reason"))
    };
    let base = vm.heap.roots.len();
    let status = sval(vm, status);
    vm.root_temp(status);
    let status_atom = vm.atoms.intern("status");
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let id = object_with(
        vm,
        SlabClass::Class1,
        header,
        PropertyFlags::DEFAULT,
        [(status_atom, status), (key, value)],
    );
    vm.heap.roots.truncate(base);
    Value::from_object(id)
}

#[optimize(size)]
fn aggregate_error(vm: &mut Vm, errors: Value) -> R<Value> {
    let proto = vm.intrinsics.promise.aggregate_error_proto;
    let id = ordinary(vm, SlabClass::Class2, proto.or(vm.intrinsics.error_proto));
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

#[optimize(size)]
fn keyed_result(vm: &mut Vm, host: Host<'_>, keys: ObjectId, values: ObjectId) -> R<Value> {
    let id = ordinary(vm, SlabClass::Class3, None);
    let result = Value::from_object(id);
    vm.root_temp(result);
    let (Some(keys_elements), Some(values_elements)) =
        (vm.heap.elements_of(keys), vm.heap.elements_of(values))
    else {
        return Ok(result);
    };
    let len = vm
        .heap
        .elements
        .len(keys_elements)
        .min(vm.heap.elements.len(values_elements));
    for index in 0..len {
        let (Some(key), Some(value)) = (
            vm.heap.elements.get_elem(keys_elements, index),
            vm.heap.elements.get_elem(values_elements, index),
        ) else {
            continue;
        };
        let key = key_kind(vm, host, key)?;
        let desc = Desc::data(value, PropertyFlags::DEFAULT);
        define_own(vm, host, id, key, &desc)?;
    }
    Ok(result)
}

/// Counts one finished element, or the end of the items, and settles the result after the
/// last one. The caller has opened a root frame that holds `combinator`.
#[optimize(size)]
fn count_down(vm: &mut Vm, host: Host<'_>, combinator: ObjectId) -> R<()> {
    let Some(mut slots) = functions::slots_mut(vm, combinator) else {
        return Ok(());
    };
    let NativeSlots::Combinator {
        kind,
        values,
        keys,
        remaining,
        target,
    } = *slots
    else {
        return Ok(());
    };
    let remaining = remaining.saturating_sub(1);
    if let NativeSlots::Combinator {
        remaining: slot, ..
    } = &mut *slots
    {
        *slot = remaining;
    }
    drop(slots);
    if remaining > 0 {
        return Ok(());
    }
    let list = Value::from_object(values);
    if kind == CombinatorKind::Any {
        let error = aggregate_error(vm, list)?;
        return protocol::settle_target(vm, host, target, Err(error));
    }
    let result = match keys {
        Some(keys) => keyed_result(vm, host, keys, values)?,
        None => list,
    };
    protocol::settle_target(vm, host, target, Ok(result))
}

/// Runs an element function. Each element counts once, whatever the thenable does with the
/// functions it got, and after the last one the list belongs to the page.
#[optimize(size)]
pub(super) fn settle_element(
    vm: &mut Vm,
    host: Host<'_>,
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
    let Some(elements) = vm.heap.elements_of(values) else {
        return Ok(());
    };
    let is_open = vm
        .heap
        .elements
        .get_elem(elements, index)
        .is_some_and(Value::is_empty);
    if remaining == 0 || !is_open {
        return Ok(());
    }
    let entry = match outcome {
        ElementOutcome::Value => value,
        _ => settled_entry(vm, value, outcome == ElementOutcome::Fulfilled),
    };
    vm.heap.elements.set_elem(elements, index, entry);
    count_down(vm, host, combinator)
}

/// Does for a promise of the engine what the element functions do for any other. Page code
/// cannot tell the difference, because it never gets to see the functions.
#[inline(never)]
pub(super) fn finish_element(
    vm: &mut Vm,
    host: Host<'_>,
    combinator: ObjectId,
    index: u32,
    outcome: Result<Value, Value>,
) {
    let Some(slot_index) = functions::slots_index(vm, combinator) else {
        return;
    };
    let Some(NativeSlots::Combinator {
        kind,
        values,
        keys,
        remaining,
        target,
    }) = vm.heap.native_slots.get_raw(slot_index).copied()
    else {
        return;
    };
    if index == SETTLED_BATCH_INDEX {
        let result = match keys {
            Some(keys) => keyed_result(vm, host, keys, values),
            None => Ok(Value::from_object(values)),
        };
        let settled = match (result, outcome) {
            (Ok(list), Ok(_)) => protocol::settle_target(vm, host, target, Ok(list)),
            (Ok(_), Err(reason)) => protocol::settle_target(vm, host, target, Err(reason)),
            (Err(error), _) => Err(error),
        };
        if settled.is_err() {
            vm.clear_pending_thrown();
        }
        return;
    }
    if kind == CombinatorKind::All
        && let Ok(value) = outcome
    {
        if remaining == 0 {
            return;
        }
        let Some(elements) = vm.heap.elements_of(values) else {
            return;
        };
        if !vm.heap.elements.set_if_empty(elements, index, value) {
            return;
        }
        let next = remaining - 1;
        if let Some(slots) = vm.heap.native_slots.slot_mut(slot_index)
            && let NativeSlots::Combinator {
                remaining: slot, ..
            } = slots
        {
            *slot = next;
        }
        if next == 0 {
            finish_combinator_done(vm, host, kind, values, keys, target);
        }
        return;
    }
    finish_element_slow(vm, host, combinator, kind, target, index, outcome);
}

#[cold]
#[inline(never)]
fn finish_element_slow(
    vm: &mut Vm,
    host: Host<'_>,
    combinator: ObjectId,
    kind: CombinatorKind,
    target: ReactionTarget,
    index: u32,
    outcome: Result<Value, Value>,
) {
    let result = match (kind, outcome) {
        (CombinatorKind::All, Err(r)) => protocol::settle_target(vm, host, target, Err(r)),
        (CombinatorKind::Any, Ok(value)) => protocol::settle_target(vm, host, target, Ok(value)),
        (CombinatorKind::AllSettled, outcome) => {
            let (entry, value) = match outcome {
                Ok(value) => (ElementOutcome::Fulfilled, value),
                Err(reason) => (ElementOutcome::Rejected, reason),
            };
            settle_element(vm, host, combinator, index, entry, value)
        }
        (_, outcome) => {
            let (Ok(value) | Err(value)) = outcome;
            settle_element(vm, host, combinator, index, ElementOutcome::Value, value)
        }
    };
    // A reaction without a target drops the error of its handler, and so does this one. The
    // value behind the error would otherwise look like that of the next one.
    if result.is_err() {
        vm.clear_pending_thrown();
    }
}

#[cold]
#[inline(never)]
fn finish_combinator_done(
    vm: &mut Vm,
    host: Host<'_>,
    kind: CombinatorKind,
    values: ObjectId,
    keys: Option<ObjectId>,
    target: ReactionTarget,
) {
    let list = Value::from_object(values);
    let result = if kind == CombinatorKind::Any {
        aggregate_error(vm, list)
            .and_then(|error| protocol::settle_target(vm, host, target, Err(error)))
    } else {
        match keys {
            Some(keys) => keyed_result(vm, host, keys, values)
                .and_then(|result| protocol::settle_target(vm, host, target, Ok(result))),
            None => protocol::settle_target(vm, host, target, Ok(list)),
        }
    };
    if result.is_err() {
        vm.clear_pending_thrown();
    }
}

/// Adds a place for the result of the next element.
/// From here on the combinator waits for one more.
#[optimize(size)]
fn add_place(vm: &mut Vm, combinator: ObjectId) -> u32 {
    let Some(NativeSlots::Combinator {
        values, remaining, ..
    }) = functions::slots(vm, combinator)
    else {
        return 0;
    };
    if let Some(mut slots) = functions::slots_mut(vm, combinator)
        && let NativeSlots::Combinator {
            remaining: slot, ..
        } = &mut *slots
    {
        *slot = remaining + 1;
    }
    append(vm, values, Value::EMPTY)
}

#[optimize(size)]
fn add_item(vm: &mut Vm, host: Host<'_>, combination: &Combination, item: Value) -> R<()> {
    if let Some((combinator, _)) = combination.record
        && let Some(NativeSlots::Combinator { values, .. }) = functions::slots(vm, combinator)
        && let Some(elements) = vm.heap.elements_of(values)
        && u64::from(vm.heap.elements.len(elements)) >= MAX_ARRAY_MATERIALIZE_LEN
    {
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(item);
        let Combination {
            ctor,
            resolve_method,
            is_plain,
            ..
        } = *combination;
        let original = vm.intrinsics.promise.resolve;
        let promise = if is_plain && resolve_method.as_object() == original {
            protocol::promise_resolve(vm, host, ctor, item)?
        } else {
            vm.call_value(resolve_method, ctor, &[item], host)?
        };
        vm.root_temp(promise);
        if is_plain
            && let Some(id) = promise.as_object()
            && protocol::plain_then(vm, id).is_some()
        {
            let reaction = match combination.record {
                Some((combinator, _)) => Reaction::Element {
                    combinator,
                    index: add_place(vm, combinator),
                },
                None => Reaction::Handlers {
                    on_fulfilled: combination.resolve.as_object(),
                    on_rejected: combination.reject.as_object(),
                    target: ReactionTarget::Nothing,
                },
            };
            state::react_to(vm, host, id, reaction);
            return Ok(());
        }
        let (on_fulfilled, on_rejected) = match combination.record {
            None => (combination.resolve, combination.reject),
            Some((combinator, kind)) => {
                let index = add_place(vm, combinator);
                let mut element = |outcome| {
                    let slots = NativeSlots::Element {
                        combinator,
                        index,
                        outcome,
                    };
                    let function = functions::alloc(vm, slots, 1);
                    vm.root_temp(function);
                    function
                };
                match kind {
                    CombinatorKind::All => (element(ElementOutcome::Value), combination.reject),
                    CombinatorKind::Any => (combination.resolve, element(ElementOutcome::Value)),
                    CombinatorKind::AllSettled => (
                        element(ElementOutcome::Fulfilled),
                        element(ElementOutcome::Rejected),
                    ),
                }
            }
        };
        protocol::invoke_then(vm, host, promise, &[on_fulfilled, on_rejected])?;
        Ok(())
    })
}

/// Fails with the reason instead of an error, because closing the iterator can run page code
/// and that would lose the value behind the error.
#[optimize(size)]
fn add_iterable(
    vm: &mut Vm,
    host: Host<'_>,
    combination: &Combination,
    iterable: Value,
) -> Result<(), Value> {
    let (iterator, next) =
        get_iterator(vm, host, iterable).map_err(|error| caught_value(vm, &error))?;
    vm.root_temp(iterator);
    vm.root_temp(next);
    loop {
        let step = vm
            .charge_work(NATIVE_WORK_PER_STEP)
            .and_then(|()| protocol_step(vm, host, iterator, next));
        let (item, done) = step.map_err(|error| caught_value(vm, &error))?;
        if done {
            return Ok(());
        }
        if let Err(error) = add_item(vm, host, combination, item) {
            let reason = caught_value(vm, &error);
            vm.root_temp(reason);
            // Whatever `return` does is dropped, as IteratorClose asks for a throw completion.
            let atom = vm.atoms.intern("return");
            if let Ok(method) = get_property(vm, host, iterator, atom)
                && is_callable(vm, method)
            {
                let _ = vm.call_value(method, iterator, &[], host);
            }
            return Err(reason);
        }
    }
}

#[optimize(size)]
fn add_properties(
    vm: &mut Vm,
    host: Host<'_>,
    combination: &Combination,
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

fn settle_plain_array(
    vm: &mut Vm,
    host: Host<'_>,
    elements_id: ElementsId,
    len: u32,
    kind: CombinatorKind,
    first_rejection: Option<Value>,
    result_promise: ObjectId,
) -> bool {
    let rejected = kind == CombinatorKind::All && first_rejection.is_some();
    let values = if rejected {
        new_list(vm)
    } else {
        new_list_with_len(vm, len as usize)
    };
    if rejected {
        for index in 0..len {
            let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
                return false;
            };
            if let Some(id) = item.as_object()
                && state::settled_outcome(vm, host, id).is_none()
            {
                return false;
            }
        }
    } else {
        let Some(elements) = vm.heap.elements_of(values) else {
            return false;
        };
        for index in 0..len {
            let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
                return false;
            };
            let entry = if let Some(id) = item.as_object() {
                let Some(outcome) = state::settled_outcome(vm, host, id) else {
                    return false;
                };
                match (kind, outcome) {
                    (CombinatorKind::All, Ok(value)) => value,
                    (CombinatorKind::AllSettled, Ok(value)) => settled_entry(vm, value, true),
                    (CombinatorKind::AllSettled, Err(reason)) => settled_entry(vm, reason, false),
                    _ => return false,
                }
            } else if kind == CombinatorKind::AllSettled {
                settled_entry(vm, item, true)
            } else {
                item
            };
            vm.heap.elements.set_elem(elements, index, entry);
        }
    }
    let record = functions::alloc(
        vm,
        NativeSlots::Combinator {
            kind,
            values,
            keys: None,
            remaining: 1,
            target: ReactionTarget::Promise(result_promise),
        },
        0,
    );
    vm.root_temp(record);
    let Some(combinator) = record.as_object() else {
        return false;
    };
    let reaction = Reaction::Element {
        combinator,
        index: SETTLED_BATCH_INDEX,
    };
    let job = if rejected {
        let Some(reason) = first_rejection else {
            return false;
        };
        vm.root_temp(reason);
        super::jobs::Job::react(reaction, Err(reason))
    } else {
        super::jobs::Job::react(reaction, Ok(Value::UNDEFINED))
    };
    super::jobs::enqueue(vm, host, job);
    true
}

/// Runs a combinator over a plain array of plain promises, without the iterator protocol.
/// `None` is `race`, whose elements only have to settle the result promise.
#[inline(never)]
fn try_combine_plain_array(
    vm: &mut Vm,
    host: Host<'_>,
    items: Value,
    kind: Option<CombinatorKind>,
    result_promise: ObjectId,
) -> bool {
    if !crate::vm::arrays_are_intact(vm) || !protocol::protocol_is_intact(vm) {
        return false;
    }
    let Some(items_id) = items.as_object() else {
        return false;
    };
    let header = vm.heap.header(items_id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
    {
        return false;
    }
    let Some(promise_proto) = vm.intrinsics.promise.proto else {
        return false;
    };
    let (elements_id, len) = match header.elements {
        None => (None, 0usize),
        Some(id) => match vm.heap.elements.get(id) {
            Some(ElementsKind::Empty) => (Some(id), 0),
            Some(ElementsKind::PackedValues(slice)) => (Some(id), slice.len()),
            _ => return false,
        },
    };
    if len == 0 {
        if vm.fuel != u64::MAX {
            if vm.fuel <= NATIVE_WORK_PER_STEP {
                return false;
            }
            let _ = vm.charge_work(NATIVE_WORK_PER_STEP);
        }
        if kind.is_none() {
            return true;
        }
        let list = new_list_with_len(vm, 0);
        let _ = protocol::settle_target(
            vm,
            host,
            ReactionTarget::Promise(result_promise),
            Ok(Value::from_object(list)),
        );
        return true;
    }
    let Some(elements_id) = elements_id else {
        return false;
    };
    let Ok(len_u32) = u32::try_from(len) else {
        return false;
    };
    let work = NATIVE_WORK_PER_STEP.saturating_mul(len as u64);
    if vm.fuel != u64::MAX && vm.fuel <= work {
        return false;
    }
    if !matches!(
        vm.heap.elements.get(elements_id),
        Some(ElementsKind::PackedValues(_))
    ) {
        return false;
    }
    let mut all_settled = true;
    let mut first_rejection = None;
    for idx in 0..len_u32 {
        let Some(item) = vm
            .heap
            .elements
            .get_elem(elements_id, idx)
            .filter(|v| !v.is_empty())
        else {
            return false;
        };
        if kind.is_none() {
            // A race settles its result once, so every item has to settle it at once.
            if !state::settles_with_primitive(vm, item, promise_proto) {
                return false;
            }
            continue;
        }
        let Some(id) = item.as_object() else {
            continue;
        };
        if !state::is_inline_plain_promise(vm, item, promise_proto) && !protocol::is_plain(vm, id) {
            return false;
        }
        match vm.promise_state(item) {
            Some((PromiseState::Pending, _)) => all_settled = false,
            Some((PromiseState::Rejected, reason)) => {
                if kind == Some(CombinatorKind::All) && first_rejection.is_none() {
                    first_rejection = Some(reason);
                }
            }
            Some(_) => {}
            None => return false,
        }
    }
    if vm.fuel != u64::MAX {
        let _ = vm.charge_work(work);
    }
    let Some(kind) = kind else {
        // Race: one reaction per item settles the result, as the resolving functions would.
        let reaction = Reaction::Handlers {
            on_fulfilled: None,
            on_rejected: None,
            target: ReactionTarget::Promise(result_promise),
        };
        for index in 0..len_u32 {
            let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
                break;
            };
            if let Some(id) = item.as_object() {
                state::react_to(vm, host, id, reaction);
            } else {
                super::jobs::enqueue(vm, host, super::jobs::Job::react(reaction, Ok(item)));
            }
        }
        return true;
    };
    if all_settled {
        return settle_plain_array(
            vm,
            host,
            elements_id,
            len_u32,
            kind,
            first_rejection,
            result_promise,
        );
    }
    let values = new_list_with_len(vm, len);
    let record = functions::alloc(
        vm,
        NativeSlots::Combinator {
            kind,
            values,
            keys: None,
            remaining: len_u32,
            target: ReactionTarget::Promise(result_promise),
        },
        0,
    );
    vm.root_temp(record);
    let Some(combinator) = record.as_object() else {
        return false;
    };
    for index in 0..len_u32 {
        let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
            break;
        };
        let reaction = Reaction::Element { combinator, index };
        if let Some(id) = item.as_object() {
            state::react_to(vm, host, id, reaction);
        } else {
            super::jobs::enqueue(vm, host, super::jobs::Job::react(reaction, Ok(item)));
        }
    }
    true
}

#[optimize(size)]
fn combine(
    vm: &mut Vm,
    host: Host<'_>,
    ctor: Value,
    items: Value,
    kind: Option<CombinatorKind>,
    keyed: bool,
) -> R<Value> {
    if !ctor.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Promise combinator called on non-object",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(items);
        let capability = protocol::new_capability(vm, host, ctor)?;
        let mut settle_target = capability.target;
        let outcome = (|| -> Result<(), Value> {
            let method = match protocol::intrinsic_resolve(vm, ctor) {
                Some(method) => method,
                None => {
                    let atom = vm.atoms.intern("resolve");
                    get_property(vm, host, ctor, atom).map_err(|error| caught_value(vm, &error))?
                }
            };
            if !is_callable(vm, method) {
                let error = err(ErrorKind::TypeError, "Promise resolve is not callable");
                return Err(caught_value(vm, &error));
            }
            vm.root_temp(method);
            if !keyed
                && let ReactionTarget::Promise(result_promise) = capability.target
                && method.as_object() == vm.intrinsics.promise.resolve
                && matches!(
                    kind,
                    None | Some(CombinatorKind::All | CombinatorKind::AllSettled)
                )
                && try_combine_plain_array(vm, host, items, kind, result_promise)
            {
                return Ok(());
            }
            let (resolve, reject) = protocol::capability_functions(vm, &capability);
            let target = ReactionTarget::functions(resolve, reject);
            settle_target = target;
            let record = kind.map(|kind| {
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
                (record.as_object().unwrap_or(values), kind)
            });
            let combination = Combination {
                ctor,
                resolve_method: method,
                resolve,
                reject,
                is_plain: matches!(capability.target, ReactionTarget::Promise(_)),
                record,
            };
            if keyed {
                add_properties(vm, host, &combination, items)
                    .map_err(|error| caught_value(vm, &error))?;
            } else {
                add_iterable(vm, host, &combination, items)?;
            }
            let Some((record, _)) = record else {
                return Ok(());
            };
            count_down(vm, host, record).map_err(|error| caught_value(vm, &error))
        })();
        if let Err(reason) = outcome {
            vm.root_temp(reason);
            protocol::settle_target(vm, host, settle_target, Err(reason))?;
        }
        Ok(capability.promise)
    })
}

macro_rules! combinator {
    ($name:ident, $kind:expr, $keyed:expr) => {
        #[optimize(size)]
        pub(super) fn $name(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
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
