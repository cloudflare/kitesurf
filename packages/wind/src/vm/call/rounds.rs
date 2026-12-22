// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs built-ins that call a function for each element in the current interpreter loop. Most of
//! these functions are shorter than the way into a nested loop and back, which each call took.

use crate::builtins::array::{makes_plain_arrays, present_at, value_at};
use crate::builtins::collections::keyed;
use crate::builtins::object::element_value;
use crate::builtins::{array_with_len, elements_from_owned};
use crate::compiler::bytecode::WIDE_SLOT_BASE;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::frame::{
    CallFrame, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH, NO_RESULT, PendingCompletion,
};
use super::super::{
    CallOutcome, ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, OpResult, ReturnOutcome,
    TIER_UP_BACK_EDGES, Vm, exception, ops, upvalue,
};
use super::callback::{constant_receiver, missing_code};
use super::start::{Place, find_plain, pass, push, rewind};
use super::{CallSite, fail_call, pop_frame_cleanup};

#[cfg(test)]
mod tests;

/// What a built-in does with the answers of its function. The number is also its shortcut, and
/// all shortcuts with a smaller one belong to other built-ins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Method(u32);

impl Method {
    pub(super) const FOR_EACH: Self = Self(64);
    pub(super) const MAP: Self = Self(65);
    pub(super) const FILTER: Self = Self(66);
    pub(super) const FIND: Self = Self(67);
    pub(super) const FIND_INDEX: Self = Self(68);
    pub(super) const SOME: Self = Self(69);
    pub(super) const EVERY: Self = Self(70);
    pub(super) const REDUCE: Self = Self(71);
    pub(super) const FOR_EACH_ENTRY: Self = Self(72);
    pub(super) const FOR_EACH_MEMBER: Self = Self(73);

    pub(super) const fn number(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub(super) fn of(shortcut: u32) -> Option<Self> {
        (shortcut >= Self::FOR_EACH.0).then_some(Self(shortcut))
    }

    /// Whether this visits a map or a set. Those have no fixed end, because they also visit what
    /// the function adds.
    fn visits_entries(self) -> bool {
        matches!(self, Self::FOR_EACH_ENTRY | Self::FOR_EACH_MEMBER)
    }

    /// Whether a hole counts as an element that is undefined. The other methods ask first if
    /// there is an element, which is a second access to pay for.
    fn reads_holes(self) -> bool {
        matches!(self, Self::FIND | Self::FIND_INDEX)
    }
}

/// The registers of a built-in while it runs. They start with those of its call, which nobody
/// else needs until that ends, and belong to the caller. So an exception leaves nothing behind.
type State = [Value; STATE];

const METHOD: usize = 0;
const SOURCE: usize = 1;
const CALLBACK: usize = 2;
const THIS: usize = 3;
/// The index of the current element. For a map or a set it is where to look for the next one,
/// as entries can move while the function runs.
const POSITION: usize = 4;
const END: usize = 5;
/// The list that is being filled or the value so far. It is empty while `reduce` has none, and
/// the first element then takes its place.
const RESULT: usize = 6;
const ELEMENT: usize = 7;
const STATE: usize = 8;

fn state(vm: &mut Vm, window: usize) -> &mut State {
    let registers = vm.regs[window..].first_chunk_mut();
    registers.expect("the caller owns these registers")
}

/// Starts `method` for the call at `site`. `None` has changed nothing and leaves the call to the
/// built-in itself, which knows all kinds of functions and objects and has the errors for them.
#[inline(never)]
pub(super) fn start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Method,
    site: CallSite,
) -> Option<CallOutcome> {
    let depth = vm.frames.last()?.call_depth(MAX_CALL_DEPTH);
    let size = usize::from(site.a) + STATE;
    if site.argc == 0 || vm.frames.len() >= depth || size > usize::from(WIDE_SLOT_BASE) {
        return None;
    }
    let window = site.window();
    let source = *vm.regs.get(window + SOURCE)?;
    let callback = *vm.regs.get(window + CALLBACK)?;
    let extra = vm.regs.get(window + THIS).copied();
    let extra = extra.filter(|_| site.argc > 1);
    let entry = find_plain(vm, callback.as_object()?)?.entry;
    let receiver = extra.filter(|_| method != Method::REDUCE);
    let this = constant_receiver(vm, entry, receiver.unwrap_or_default())?;
    let object = source.as_object()?;
    let (position, end, result) = if method.visits_entries() {
        let entries = method == Method::FOR_EACH_ENTRY;
        let kind = if entries {
            ObjectKind::Map
        } else {
            ObjectKind::Set
        };
        if vm.heap.kind_of(object) != kind {
            return None;
        }
        (0, 0, Value::UNDEFINED)
    } else {
        let length = dense_length(vm, object)?;
        let result = match method {
            Method::MAP => new_list(vm, source, length)?,
            Method::FILTER => new_list(vm, source, 0)?,
            Method::REDUCE => extra.unwrap_or(Value::EMPTY),
            _ => Value::UNDEFINED,
        };
        (-1, length as i32, result)
    };
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = site.resume_pc;
    }
    *state(vm, window) = [
        Value::from_i32(method.0 as i32),
        source,
        callback,
        this,
        Value::from_i32(position),
        Value::from_i32(end),
        result,
        Value::UNDEFINED,
    ];
    Some(match next(vm, host, window, &mut false) {
        Ok(None) => CallOutcome::Pushed,
        Ok(Some(value)) => {
            complete(vm, window, value);
            CallOutcome::Value(value)
        }
        Err(error) => fail_call(vm, site.instr_pc, error),
    })
}

/// The length of an array that keeps it with its elements. In a sparse one most indices are
/// missing, and there the search for the next element takes longer than any call.
fn dense_length(vm: &Vm, array: ObjectId) -> Option<u32> {
    let header = vm.heap.header(array);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return None;
    }
    match vm.heap.elements.get(header.elements?)? {
        ElementsKind::Sparse(_) => None,
        kind => Some(kind.len()),
    }
}

/// Creates the array for the results. No script can see it before it is complete, so it holds
/// them in the simplest form until then. A species of the page gets its elements one by one.
fn new_list(vm: &mut Vm, source: Value, length: u32) -> Option<Value> {
    if !makes_plain_arrays(vm, source) {
        return None;
    }
    let list = array_with_len(vm, length).ok()?;
    if length == 0 {
        let elements = vm.heap.elements_of(list.as_object()?)?;
        *vm.heap.elements.get_mut(elements)? = ElementsKind::PackedValues(Vec::new());
    }
    Some(list)
}

/// Goes on with the built-in in whose function the top frame is, now that this returns `value`.
/// `None` is for all other frames.
#[inline(always)]
pub(crate) fn finish_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<ReturnOutcome> {
    let frame = vm.frames.last()?;
    if frame.flags & (FRAME_IS_ROUND | FRAME_IS_INVOKE) != FRAME_IS_ROUND {
        return None;
    }
    let frame = *frame;
    Some(go_on(vm, host, frame, value))
}

fn go_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    mut value: Value,
) -> ReturnOutcome {
    if vm.open_upvals_top > frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    let mut running = !frame.has_cold();
    if !running {
        value = end_unusual(vm, frame, value);
    }
    let window = frame.reg_base as usize - STATE;
    let outcome = match judge(vm, window, value) {
        Some(result) => Ok(Some(result)),
        None => next(vm, host, window, &mut running),
    };
    if let Ok(None) = outcome {
        return count_round(vm, host);
    }
    if running {
        vm.frames.pop();
    }
    match outcome {
        Ok(result) => {
            complete(vm, window, result.unwrap_or_default());
            ReturnOutcome::Resumed
        }
        Err(error) => throw(vm, error),
    }
}

/// Removes a frame with a cold part. That can hold the value of a `return` which a `finally`
/// came after, and nothing of it may be left for the next call.
fn end_unusual(vm: &mut Vm, frame: CallFrame, value: Value) -> Value {
    let completion = exception::take_pending_completion(vm, vm.frames.len() - 1);
    pop_frame_cleanup(vm, frame);
    match completion {
        Some(PendingCompletion::Return(returned)) => returned,
        _ => value,
    }
}

/// Uses what the function has returned for the current element. A result ends the built-in, no
/// matter how many elements are left.
fn judge(vm: &mut Vm, window: usize, value: Value) -> Option<Value> {
    let [method, .., position, _, result, element] = *state(vm, window);
    match Method(method.as_i32_unchecked() as u32) {
        Method::REDUCE => state(vm, window)[RESULT] = value,
        Method::MAP => store(vm, result, position, value),
        Method::FILTER if ops::to_boolean(vm, value) => append(vm, result, element),
        Method::FIND if ops::to_boolean(vm, value) => return Some(element),
        Method::FIND_INDEX if ops::to_boolean(vm, value) => return Some(position),
        Method::SOME if ops::to_boolean(vm, value) => return Some(Value::TRUE),
        Method::EVERY if !ops::to_boolean(vm, value) => return Some(Value::FALSE),
        _ => {}
    }
    None
}

fn store(vm: &mut Vm, list: Value, position: Value, value: Value) {
    let elements = list.as_object().and_then(|id| vm.heap.elements_of(id));
    let index = position.as_i32_unchecked() as u32;
    if let Some(elements) = elements
        && let Some(mut kind) = vm.heap.elements.get_mut_storing_at(elements, index, value)
        && let ElementsKind::PackedValues(values) = &mut *kind
        && let Some(slot) = values.get_mut(index as usize)
    {
        *slot = value;
    }
}

fn append(vm: &mut Vm, list: Value, value: Value) {
    let elements = list.as_object().and_then(|id| vm.heap.elements_of(id));
    let end = elements.map_or(0, |elements| vm.heap.elements.len(elements));
    if let Some(elements) = elements
        && let Some(mut kind) = vm.heap.elements.get_mut_at(elements, end)
        && let ElementsKind::PackedValues(values) = &mut *kind
    {
        values.push(value);
    }
}

/// Stores numbers without their tags once all results are known, as every other array does. The
/// methods of arrays are faster for those.
fn pack(vm: &mut Vm, list: Value) {
    let elements = list.as_object().and_then(|id| vm.heap.elements_of(id));
    if let Some(elements) = elements
        && let Some(mut kind) = vm.heap.elements.get_mut(elements)
        && let ElementsKind::PackedValues(values) = &mut *kind
    {
        let values = core::mem::take(values);
        *kind = elements_from_owned(values);
    }
}

/// Calls the function for the next element, or returns the result when there is none. `running`
/// tells whether the frame of the last call is still there, and is false once it is not.
fn next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    running: &mut bool,
) -> Result<Option<Value>, JsError> {
    let [method, source, _, this, ..] = *state(vm, window);
    let method = Method(method.as_i32_unchecked() as u32);
    let (value, key) = loop {
        let item = if method.visits_entries() {
            next_entry(vm, window, method, source)
        } else {
            next_element(vm, host, window, method, source, running)?
        };
        let Some(item) = item else {
            return finish(vm, window, method).map(Some);
        };
        let so_far = &mut state(vm, window)[RESULT];
        if method != Method::REDUCE || !so_far.is_empty() {
            break item;
        }
        *so_far = item.0;
    };
    // A round takes as much of the budget as one of a loop. The error belongs to the built-in, as
    // a function that catches it could otherwise keep adding to the set it is called for.
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    let base = window + STATE;
    if method == Method::REDUCE {
        let so_far = state(vm, window)[RESULT];
        call(vm, window, *running, 4)?;
        pass(vm, base, this, [so_far, value, key, source]);
    } else {
        call(vm, window, *running, 3)?;
        pass(vm, base, this, [value, key, source]);
    }
    Ok(None)
}

/// Makes the function start with `argc` arguments, which the caller fills in. The frame of the
/// last call will do for the next one, as both run the same code in the same registers.
#[inline(always)]
fn call(vm: &mut Vm, window: usize, running: bool, argc: usize) -> Result<(), JsError> {
    if running {
        rewind(vm, argc);
        return Ok(());
    }
    // Code of the page can have run since the last look at the function. The embedder may have
    // evicted it then, or its stub was replaced, so this has to find it again.
    let callee = state(vm, window)[CALLBACK];
    let target = callee.as_object().and_then(|callee| find_plain(vm, callee));
    let Some(target) = target else {
        return Err(missing_code(vm, callee));
    };
    let place = Place {
        ret_dst: NO_RESULT,
        flags: FRAME_IS_ROUND,
        ..Place::new(window + STATE, argc)
    };
    push(vm, &target, place);
    Ok(())
}

/// Finds the next element and its index. The function may have changed the array in any way, so
/// each round starts from the array itself.
fn next_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    method: Method,
    source: Value,
    running: &mut bool,
) -> Result<Option<(Value, Value)>, JsError> {
    let Some(array) = source.as_object() else {
        return Ok(None);
    };
    loop {
        let registers = state(vm, window);
        let position = registers[POSITION].as_i32_unchecked() + 1;
        if position >= registers[END].as_i32_unchecked() {
            return Ok(None);
        }
        let key = Value::from_i32(position);
        registers[POSITION] = key;
        let found = match element_value(vm, array, position as u32) {
            Some(value) => {
                let accesses = if method.reads_holes() { 1 } else { 2 };
                vm.charge_work(accesses * ELEMENT_ACCESS_WORK)?;
                Some(value)
            }
            None => {
                // This can run a getter, which may look at the stack. The function has returned
                // by then, so its frame has to be gone.
                if core::mem::take(running) {
                    vm.frames.pop();
                }
                look_up(vm, host, method, source, position as u64)?
            }
        };
        if let Some(value) = found {
            state(vm, window)[ELEMENT] = value;
            return Ok(Some((value, key)));
        }
    }
}

#[inline(never)]
fn look_up(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Method,
    source: Value,
    index: u64,
) -> Result<Option<Value>, JsError> {
    if method.reads_holes() {
        value_at(vm, host, source, index).map(Some)
    } else {
        present_at(vm, host, source, index)
    }
}

fn next_entry(vm: &mut Vm, window: usize, method: Method, source: Value) -> Option<(Value, Value)> {
    let payload = vm.heap.kind_payload_of(source.as_object()?).1;
    let mut cursor = state(vm, window)[POSITION].as_f64()? as u64;
    let (key, value) = if method == Method::FOR_EACH_ENTRY {
        keyed::next_entry::<(Value, Value)>(vm, payload, &mut cursor)?
    } else {
        let member = keyed::next_entry::<Value>(vm, payload, &mut cursor)?;
        (member, member)
    };
    state(vm, window)[POSITION] = Value::from_number(cursor as f64);
    Some((value, key))
}

/// The result after the last element, when none has ended the built-in before. Only `reduce` can
/// fail here, if it got no first value and found no element either.
fn finish(vm: &mut Vm, window: usize, method: Method) -> Result<Value, JsError> {
    let result = state(vm, window)[RESULT];
    Ok(match method {
        Method::MAP | Method::FILTER => {
            pack(vm, result);
            result
        }
        Method::REDUCE if result.is_empty() => {
            let message = "Reduce of empty array with no initial value";
            return Err(JsError::new(ErrorKind::TypeError, message));
        }
        Method::REDUCE => result,
        Method::FIND_INDEX => Value::from_i32(-1),
        Method::SOME => Value::FALSE,
        Method::EVERY => Value::TRUE,
        _ => Value::UNDEFINED,
    })
}

/// Leaves the result where the call wants it, in its first register. The others can lie beyond
/// those that the caller uses itself, and would keep their values alive for as long as it runs.
fn complete(vm: &mut Vm, window: usize, result: Value) {
    let mut registers = [Value::UNDEFINED; STATE];
    registers[METHOD] = result;
    *state(vm, window) = registers;
}

/// Throws an error where the built-in was called. The caller goes on right after its call, so
/// the word before that belongs to it.
fn throw(vm: &mut Vm, error: JsError) -> ReturnOutcome {
    let resume_pc = vm.frames.last().map_or(0, |caller| caller.pc);
    match exception::raise_error(vm, resume_pc.saturating_sub(1), error) {
        OpResult::Unhandled => ReturnOutcome::Finished(Value::UNDEFINED),
        _ => ReturnOutcome::Resumed,
    }
}

/// Does what a loop does when it jumps back, once the next call has all it needs in registers. V8
/// never replaces a running Wasm function, so a long loop has to leave it now and then.
fn count_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> ReturnOutcome {
    vm.safe_point(host);
    vm.tier_up.rounds = vm.tier_up.rounds.wrapping_add(1);
    if !vm.tier_up.rounds.is_multiple_of(TIER_UP_BACK_EDGES) {
        return ReturnOutcome::Resumed;
    }
    vm.tier_up_yields = vm.tier_up_yields.saturating_add(1);
    ReturnOutcome::Yield
}
