// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collects a custom iterable directly into a packed array under a single stack guard, avoiding
//! intermediate `Vec<Value>` copies when `[Symbol.iterator]` and `next` are plain closures.

use crate::atom::Atom;
use crate::compiler::bytecode::{CHECK_ITERATOR, CHECK_STEP_RESULT};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::call::ERR_MAX_STACK;
use crate::vm::call::start::{Place, Target, find_plain, pass, push};
use crate::vm::frame::{FRAME_COLLECTS, FRAME_IS_GUARDED, FRAME_IS_INVOKE, MAX_CALL_DEPTH};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm, call_text, iter, known_error, plain_object, property, slot};

use super::{driver, missing_code, range_error, read_step, run};

pub(crate) enum CustomCollect {
    Array(Value),
    Fallback(Value, Value),
    None,
}

/// Runs `[Symbol.iterator]()` and plain `next()` under one stack guard onto `vm.handle_stack`.
/// Returns `None` before side effects or `Fallback` if `next` needs the generic iterator loop.
#[inline(never)]
pub(crate) fn collect_custom_iterable_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    source_id: ObjectId,
) -> Result<CustomCollect, JsError> {
    let Some(method) = plain_object::read_cached(vm, source_id, iter::iterator_atom()) else {
        return Ok(CustomCollect::None);
    };
    if method.is_nullish() {
        return Ok(CustomCollect::None);
    }
    let Some(method_id) = method.as_object() else {
        return Ok(CustomCollect::None);
    };
    let Some(method_target) = find_plain(vm, method_id) else {
        return Ok(CustomCollect::None);
    };
    slot::with_slot(vm, |vm| {
        if !vm.enter_stack_guard(1) {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        vm.clear_pending_thrown();
        driver::guarded_loop(vm, host, true, None, |vm, host, _| {
            slot::with_active_frame_guard(|| {
                collect_custom_guarded(vm, host, source, method, method_target)
            })
        })
    })
}

fn collect_custom_guarded(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    method: Value,
    method_target: Target,
) -> Result<CustomCollect, JsError> {
    vm.root_temp(method);
    vm.check_runnable()?;
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    push_plain_zero(vm, &method_target, source, 0)?;
    let iterator = run(vm, host)?;
    let Some(iter_id) = iterator.as_object() else {
        return Err(known_error::not_an_object(vm, iterator, CHECK_ITERATOR));
    };
    vm.root_temp(iterator);
    let next = if let Some(found) = plain_object::read_cached(vm, iter_id, Atom::NEXT) {
        found
    } else {
        property::get_property(vm, host, iterator, Atom::NEXT)?
    };
    if !property::is_callable(vm, next) {
        return Err(call_text::value_not_a_function(vm, next));
    }
    vm.root_temp(next);
    let Some(next_id) = next.as_object() else {
        return Ok(CustomCollect::Fallback(iterator, next));
    };
    let Some(next_target) = find_plain(vm, next_id).filter(|t| t.entry.parameters() == 0) else {
        return Ok(CustomCollect::Fallback(iterator, next));
    };
    let first = vm.handle_stack.len();
    push_plain_zero(vm, &next_target, iterator, FRAME_COLLECTS)?;
    let step = match run(vm, host) {
        Ok(step) => step,
        Err(err) => {
            vm.handle_stack.truncate(first);
            return Err(err);
        }
    };
    if !step.is_empty()
        && let Err(err) = collect_next_rest(vm, host, iterator, next_id, step, first)
    {
        vm.handle_stack.truncate(first);
        return Err(err);
    }
    let kind = crate::builtins::array_ops::kind_from_values(&vm.handle_stack[first..]);
    let array = crate::vm::new_array(vm, kind);
    vm.handle_stack.truncate(first);
    if vm.handle_stack.capacity() > 1024 {
        vm.handle_stack.shrink_to(1024);
    }
    Ok(CustomCollect::Array(array))
}

#[cold]
#[inline(never)]
fn collect_next_rest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next_id: ObjectId,
    mut step: Value,
    first: usize,
) -> Result<(), JsError> {
    loop {
        let Some(step_id) = step.as_object() else {
            return Err(known_error::not_an_object(vm, step, CHECK_STEP_RESULT));
        };
        let Some(value) = read_step(vm, host, step, step_id)? else {
            return Ok(());
        };
        if vm.handle_stack.len() - first >= u32::MAX as usize {
            return Err(range_error());
        }
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        vm.handle_stack.try_reserve(1).map_err(|_| range_error())?;
        vm.handle_stack.push(value);
        vm.safe_point(host);
        if vm.parked_gen.is_some() {
            iter::spill_parked(vm);
        }
        let Some(refreshed) = find_plain(vm, next_id) else {
            return Err(missing_code(vm, Value::from_object(next_id)));
        };
        push_plain_zero(vm, &refreshed, iterator, FRAME_COLLECTS)?;
        step = run(vm, host)?;
        if step.is_empty() {
            return Ok(());
        }
    }
}

#[inline(always)]
fn push_plain_zero(
    vm: &mut Vm,
    target: &Target,
    this: Value,
    extra_flags: u16,
) -> Result<(), JsError> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    if vm.parked_gen.is_some() {
        iter::spill_parked(vm);
    }
    let base = vm.register_top();
    let place = Place {
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | extra_flags,
        ..Place::new(base, 0)
    };
    push(vm, target, place);
    pass(vm, base, this, &[]);
    Ok(())
}
