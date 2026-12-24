// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs built-ins that call a function for each element in the current interpreter loop. Most of
//! these functions are shorter than the way into a nested loop and back, which each call took.

use crate::builtins::array::{makes_plain_arrays, present_at, value_at};
use crate::builtins::collections::keyed;
use crate::builtins::{array_with_len, elements_from_owned};
use crate::compiler::bytecode::WIDE_SLOT_BASE;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::frame::{
    CallFrame, FRAME_HAS_COLD, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH, NO_RESULT,
    PendingCompletion,
};
use super::super::packed::Packed;
use super::super::{
    CallOutcome, ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, OpResult, ReturnOutcome,
    TIER_UP_BACK_EDGES, Vm, exception, ops, upvalue,
};
use super::callback::{constant_receiver, missing_code};
use super::start::{Place, find_plain, pass, push, rewind_known};
use super::{fail_call, pop_frame_cleanup};

#[cfg(test)]
mod tests;

/// What a built-in does with the answers of its function. The number is also its shortcut, and
/// all shortcuts with a smaller one belong to other built-ins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Method(u32);

impl Method {
    pub(super) const FOR_EACH: Self = Self(67);
    pub(super) const MAP: Self = Self(68);
    pub(super) const FILTER: Self = Self(69);
    pub(super) const FIND: Self = Self(70);
    pub(super) const FIND_INDEX: Self = Self(71);
    pub(super) const SOME: Self = Self(72);
    pub(super) const EVERY: Self = Self(73);
    pub(super) const REDUCE: Self = Self(74);
    pub(super) const FOR_EACH_ENTRY: Self = Self(75);
    pub(super) const FOR_EACH_MEMBER: Self = Self(76);

    pub(super) const fn number(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub(super) fn of(shortcut: u32) -> Option<Self> {
        matches!(shortcut, 67..=76).then_some(Self(shortcut))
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

    #[inline(always)]
    fn needs_element(self) -> bool {
        matches!(self, Self::FIND | Self::FILTER)
    }

    #[inline(always)]
    fn element_work(self) -> u64 {
        if self.reads_holes() {
            ELEMENT_ACCESS_WORK
        } else {
            2 * ELEMENT_ACCESS_WORK
        }
    }
}

#[inline(always)]
fn pack_method(method: Method, params: usize) -> Value {
    let params = params.min(usize::from(u16::MAX)) as u32;
    Value::from_i32((method.0 | (params << 8)) as i32)
}

#[inline(always)]
fn unpack_method(word: Value) -> (Method, usize) {
    let raw = word.as_i32_unchecked() as u32;
    (Method(raw & 0xFF), (raw >> 8) as usize)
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

#[inline(always)]
fn state(vm: &mut Vm, window: usize) -> &mut State {
    let registers = vm.regs[window..].first_chunk_mut();
    registers.expect("the caller owns these registers")
}

/// Starts `method` for the call at `site`. `Value::EMPTY` has changed nothing and leaves the call
/// to the built-in itself, which knows all kinds of functions and objects and has the errors.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Method,
    window: usize,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    let Some(frame) = vm.frames.last() else {
        return Value::EMPTY.to_bits();
    };
    let depth = frame.call_depth(MAX_CALL_DEPTH);
    let size = usize::from(a) + STATE;
    if argc == 0 || vm.frames.len() >= depth || size > usize::from(WIDE_SLOT_BASE) {
        return Value::EMPTY.to_bits();
    }
    let Some(source) = vm.regs.get(window + SOURCE).copied() else {
        return Value::EMPTY.to_bits();
    };
    let Some(callback) = vm.regs.get(window + CALLBACK).copied() else {
        return Value::EMPTY.to_bits();
    };
    let extra = vm.regs.get(window + THIS).copied();
    let extra = extra.filter(|_| argc > 1);
    let Some(callback_id) = callback.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let Some(entry) = find_plain(vm, callback_id).map(|target| target.entry) else {
        return Value::EMPTY.to_bits();
    };
    let receiver = extra.filter(|_| method != Method::REDUCE);
    let Some(this) = constant_receiver(vm, entry, receiver.unwrap_or_default()) else {
        return Value::EMPTY.to_bits();
    };
    let Some(object) = source.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let (position, end, result) = if method.visits_entries() {
        let entries = method == Method::FOR_EACH_ENTRY;
        let kind = if entries {
            ObjectKind::Map
        } else {
            ObjectKind::Set
        };
        if vm.heap.kind_of(object) != kind {
            return Value::EMPTY.to_bits();
        }
        (0, 0, Value::UNDEFINED)
    } else {
        let Some(length) = dense_length(vm, object) else {
            return Value::EMPTY.to_bits();
        };
        let result = match method {
            Method::MAP => match new_list(vm, source, length) {
                Some(list) => list,
                None => return Value::EMPTY.to_bits(),
            },
            Method::FILTER => match new_list(vm, source, 0) {
                Some(list) => list,
                None => return Value::EMPTY.to_bits(),
            },
            Method::REDUCE => extra.unwrap_or(Value::EMPTY),
            _ => Value::UNDEFINED,
        };
        (-1, length as i32, result)
    };
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    *state(vm, window) = [
        pack_method(method, entry.parameters()),
        source,
        callback,
        this,
        Value::from_i32(position),
        Value::from_i32(end),
        result,
        Value::UNDEFINED,
    ];
    let outcome = match next(vm, host, window, &mut false) {
        Ok(None) => CallOutcome::Pushed,
        Ok(Some(value)) => {
            complete(vm, window, value);
            CallOutcome::Value(value)
        }
        Err(error) => fail_call(vm, instr_pc, error),
    };
    Packed::from_call(outcome).to_bits()
}

/// The length of an array that keeps it with its elements. In a sparse one most indices are
/// missing, and there the search for the next element takes longer than any call.
fn dense_length(vm: &Vm, array: ObjectId) -> Option<u32> {
    let header = vm.heap.header(array);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(0);
    };
    match vm.heap.elements.get(elements)? {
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
        let id = list.as_object()?;
        let elements = vm
            .heap
            .alloc_elements(ElementsKind::PackedValues(Vec::new()));
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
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
    let (reg_base, has_cold) = (frame.reg_base, frame.has_cold());
    Some(go_on(vm, host, reg_base, has_cold, value))
}

#[inline(always)]
fn continues_fast(method: Method, value: Value) -> bool {
    match method {
        Method::FIND | Method::FIND_INDEX | Method::SOME => {
            value.to_bits() == Value::FALSE.to_bits()
        }
        Method::EVERY => value.to_bits() == Value::TRUE.to_bits(),
        Method::FILTER => value.is_bool(),
        _ => true,
    }
}

#[inline(always)]
fn next_round_fuel(vm: &Vm, method: Method) -> Option<Option<(u64, u64)>> {
    let fuel = vm.fuel;
    if fuel == u64::MAX {
        return Some(None);
    }
    let total = vm
        .work_remainder
        .wrapping_add(NATIVE_WORK_PER_STEP + method.element_work());
    let steps = total / NATIVE_WORK_PER_STEP;
    if fuel > steps {
        Some(Some((fuel - steps, total % NATIVE_WORK_PER_STEP)))
    } else {
        None
    }
}

/// Steps a dense-array round inside `fast_return` so hot callbacks never leave `run_frames`.
/// Returns `false` without mutating state for any cold, terminating, or non-dense case.
#[inline(always)]
pub(super) fn step_fast(vm: &mut Vm, reg_base: u32, flags: u16, value: Value) -> bool {
    if flags & FRAME_HAS_COLD != 0 {
        return false;
    }
    let Some(window) = (reg_base as usize).checked_sub(STATE) else {
        return false;
    };
    let Some(regs) = vm.regs.get(window..window + STATE) else {
        return false;
    };
    let (method, params) = unpack_method(regs[METHOD]);
    if method.visits_entries() {
        return false;
    }
    let is_reduce = method == Method::REDUCE;
    let argc = if is_reduce { 4 } else { 3 };
    if params > argc || !continues_fast(method, value) {
        return false;
    }
    let pos = regs[POSITION].as_i32_unchecked();
    let end = regs[END].as_i32_unchecked();
    let position = pos + 1;
    if position >= end {
        return false;
    }
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return false;
    }
    let Some(next_fuel) = next_round_fuel(vm, method) else {
        return false;
    };
    let source = regs[SOURCE];
    let Some(elem) = source
        .as_object()
        .and_then(|id| dense_element(vm, id, position as u32))
    else {
        return false;
    };
    let base = window + STATE;
    if vm.regs.len() < base + 1 + argc {
        return false;
    }
    let (this, result, element) = (regs[THIS], regs[RESULT], regs[ELEMENT]);
    if method == Method::MAP {
        store(vm, result, pos as u32, value);
    } else if method == Method::FILTER && value.to_bits() == Value::TRUE.to_bits() {
        append(vm, result, element);
    }
    if vm.open_upvals_top > reg_base {
        upvalue::close_upvalues(vm, reg_base);
    }
    vm.tier_up.rounds = rounds;
    if let Some((fuel, rem)) = next_fuel {
        vm.fuel = fuel;
        vm.work_remainder = rem;
    }
    let key = Value::from_i32(position);
    if let Some(all) = vm.regs.get_mut(window..base + 1 + argc) {
        all[POSITION] = key;
        if is_reduce {
            all[RESULT] = value;
            all[STATE] = this;
            all[STATE + 1] = value;
            all[STATE + 2] = elem;
            all[STATE + 3] = key;
            all[STATE + 4] = source;
        } else {
            if method.needs_element() {
                all[ELEMENT] = elem;
            }
            all[STATE] = this;
            all[STATE + 1] = elem;
            all[STATE + 2] = key;
            all[STATE + 3] = source;
        }
    }
    if cfg!(test) {
        rewind_known(vm, argc, params);
    } else if let Some(frame) = vm.frames.last_mut() {
        frame.pc = 0;
    }
    true
}

#[inline(always)]
fn go_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reg_base: u32,
    has_cold: bool,
    value: Value,
) -> ReturnOutcome {
    if vm.open_upvals_top > reg_base {
        upvalue::close_upvalues(vm, reg_base);
    }
    if has_cold {
        return go_on_cold(vm, host, value);
    }
    let window = reg_base as usize - STATE;
    let regs = state(vm, window);
    let (method, params) = unpack_method(regs[METHOD]);
    if method.visits_entries() {
        return go_on_slow(vm, host, window, true);
    }
    let pos = regs[POSITION].as_i32_unchecked();
    let end = regs[END].as_i32_unchecked();
    let source = regs[SOURCE];
    let this = regs[THIS];
    let result = regs[RESULT];
    let element = regs[ELEMENT];
    if method == Method::REDUCE {
        regs[RESULT] = value;
    }
    if let Some(done) = judge_fast(vm, method, pos, value, result, element) {
        return finish_early(vm, window, done);
    }
    let position = pos + 1;
    if position >= end {
        return finish_end(vm, window, method);
    }
    let Some(elem) = source
        .as_object()
        .and_then(|id| dense_element(vm, id, position as u32))
    else {
        return go_on_slow(vm, host, window, true);
    };
    if let Err(error) = charge_work(vm, NATIVE_WORK_PER_STEP + method.element_work()) {
        return fail_running(vm, error);
    }
    let key = Value::from_i32(position);
    let base = window + STATE;
    if method == Method::REDUCE {
        if let Some(all) = vm.regs.get_mut(window..base + 5) {
            all[POSITION] = key;
            all[STATE] = this;
            all[STATE + 1] = value;
            all[STATE + 2] = elem;
            all[STATE + 3] = key;
            all[STATE + 4] = source;
        }
        rewind_known(vm, 4, params);
    } else {
        if let Some(all) = vm.regs.get_mut(window..base + 4) {
            all[POSITION] = key;
            if method.needs_element() {
                all[ELEMENT] = elem;
            }
            all[STATE] = this;
            all[STATE + 1] = elem;
            all[STATE + 2] = key;
            all[STATE + 3] = source;
        }
        rewind_known(vm, 3, params);
    }
    count_round(vm, host)
}

#[inline(always)]
fn judge_fast(
    vm: &mut Vm,
    method: Method,
    pos: i32,
    value: Value,
    result: Value,
    element: Value,
) -> Option<Value> {
    match method {
        Method::FIND => is_truthy(vm, value).then_some(element),
        Method::FIND_INDEX => is_truthy(vm, value).then(|| Value::from_i32(pos)),
        Method::SOME => is_truthy(vm, value).then_some(Value::TRUE),
        Method::EVERY => (!is_truthy(vm, value)).then_some(Value::FALSE),
        Method::MAP => {
            store(vm, result, pos as u32, value);
            None
        }
        Method::FILTER => {
            if is_truthy(vm, value) {
                append(vm, result, element);
            }
            None
        }
        _ => None,
    }
}

/// Reads an existing element directly without a cross-module call. Holes and out-of-bounds
/// indices return `None` so the caller falls back to the full lookup path.
#[inline(always)]
fn dense_element(vm: &Vm, array: ObjectId, index: u32) -> Option<Value> {
    let elements = vm.heap.elements_of(array)?;
    match vm.heap.elements.get(elements)? {
        ElementsKind::PackedI32(data) => data.get(index as usize).map(|&v| Value::from_i32(v)),
        ElementsKind::PackedValues(data) => {
            data.get(index as usize).copied().filter(|v| !v.is_empty())
        }
        ElementsKind::PackedF64(data) => data.get(index as usize).map(|&v| Value::from_f64(v)),
        ElementsKind::Sparse(_) | ElementsKind::Empty => None,
    }
}

/// Tests truthiness inline for booleans, which predicates return almost every time. Non-boolean
/// results go to `ops::to_boolean` out of line to keep the hot frame small.
#[inline(always)]
fn is_truthy(vm: &Vm, value: Value) -> bool {
    if value.is_bool() {
        value.to_bits() == Value::TRUE.to_bits()
    } else {
        is_truthy_slow(vm, value)
    }
}

#[cold]
#[inline(never)]
fn is_truthy_slow(vm: &Vm, value: Value) -> bool {
    ops::to_boolean(vm, value)
}

#[inline(always)]
fn charge_work(vm: &mut Vm, units: u64) -> Result<(), JsError> {
    let fuel = vm.fuel;
    if fuel == u64::MAX {
        return Ok(());
    }
    let total = vm.work_remainder.wrapping_add(units);
    let steps = total / NATIVE_WORK_PER_STEP;
    if fuel > steps {
        vm.work_remainder = total % NATIVE_WORK_PER_STEP;
        vm.fuel = fuel - steps;
        return Ok(());
    }
    charge_work_slow(vm, units)
}

#[cold]
#[inline(never)]
fn charge_work_slow(vm: &mut Vm, units: u64) -> Result<(), JsError> {
    vm.charge_work(units)
}

#[cold]
#[inline(never)]
fn go_on_cold(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> ReturnOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ReturnOutcome::Resumed;
    };
    let value = end_unusual(vm, frame, value);
    let window = frame.reg_base as usize - STATE;
    let regs = state(vm, window);
    let (method, _) = unpack_method(regs[METHOD]);
    let pos = regs[POSITION].as_i32_unchecked();
    let result = regs[RESULT];
    let element = regs[ELEMENT];
    if method == Method::REDUCE {
        regs[RESULT] = value;
    }
    if !method.visits_entries()
        && let Some(done) = judge_fast(vm, method, pos, value, result, element)
    {
        complete(vm, window, done);
        return ReturnOutcome::Resumed;
    }
    go_on_slow(vm, host, window, false)
}

#[inline(never)]
fn go_on_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    mut running: bool,
) -> ReturnOutcome {
    let outcome = next(vm, host, window, &mut running);
    if let Ok(None) = outcome {
        return match count_round(vm, host) {
            ReturnOutcome::Rewound => ReturnOutcome::Resumed,
            other => other,
        };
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

#[cold]
#[inline(never)]
fn finish_early(vm: &mut Vm, window: usize, result: Value) -> ReturnOutcome {
    vm.frames.pop();
    complete(vm, window, result);
    ReturnOutcome::Resumed
}

#[cold]
#[inline(never)]
fn finish_end(vm: &mut Vm, window: usize, method: Method) -> ReturnOutcome {
    vm.frames.pop();
    match finish(vm, window, method) {
        Ok(result) => {
            complete(vm, window, result);
            ReturnOutcome::Resumed
        }
        Err(error) => throw(vm, error),
    }
}

#[cold]
#[inline(never)]
fn fail_running(vm: &mut Vm, error: JsError) -> ReturnOutcome {
    vm.frames.pop();
    throw(vm, error)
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

#[inline(never)]
fn store(vm: &mut Vm, list: Value, index: u32, value: Value) {
    let elements = list.as_object().and_then(|id| vm.heap.elements_of(id));
    if let Some(elements) = elements
        && let Some(mut kind) = vm.heap.elements.get_mut_storing_at(elements, index, value)
        && let ElementsKind::PackedValues(values) = &mut *kind
        && let Some(slot) = values.get_mut(index as usize)
    {
        *slot = value;
    }
}

#[inline(never)]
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
    let regs = state(vm, window);
    let (method, params) = unpack_method(regs[METHOD]);
    let (source, this) = (regs[SOURCE], regs[THIS]);
    let (value, key, work) = loop {
        let item = if method.visits_entries() {
            next_entry(vm, window, method, source).map(|(value, key)| (value, key, 0))
        } else {
            next_element(vm, host, window, method, source, running)?
        };
        let Some(item) = item else {
            return finish(vm, window, method).map(Some);
        };
        if method == Method::REDUCE && state(vm, window)[RESULT].is_empty() {
            if item.2 != 0 {
                charge_work(vm, item.2)?;
            }
            state(vm, window)[RESULT] = item.0;
            continue;
        }
        break item;
    };
    // A round takes as much of the budget as one of a loop. The error belongs to the built-in, as
    // a function that catches it could otherwise keep adding to the set it is called for.
    charge_work(vm, NATIVE_WORK_PER_STEP + work)?;
    let base = window + STATE;
    if method == Method::REDUCE {
        let so_far = state(vm, window)[RESULT];
        call(vm, window, *running, 4, params)?;
        pass(vm, base, this, [so_far, value, key, source]);
    } else {
        call(vm, window, *running, 3, params)?;
        pass(vm, base, this, [value, key, source]);
    }
    Ok(None)
}

/// Makes the function start with `argc` arguments, which the caller fills in. The frame of the
/// last call will do for the next one, as both run the same code in the same registers.
#[inline(always)]
fn call(
    vm: &mut Vm,
    window: usize,
    running: bool,
    argc: usize,
    params: usize,
) -> Result<(), JsError> {
    if running {
        rewind_known(vm, argc, params);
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
) -> Result<Option<(Value, Value, u64)>, JsError> {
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
        let (found, work) = match dense_element(vm, array, position as u32) {
            Some(value) => (Some(value), method.element_work()),
            None => {
                // This can run a getter, which may look at the stack. The function has returned
                // by then, so its frame has to be gone.
                if core::mem::take(running) {
                    vm.frames.pop();
                }
                (look_up(vm, host, method, source, position as u64)?, 0)
            }
        };
        if let Some(value) = found {
            if method.needs_element() {
                state(vm, window)[ELEMENT] = value;
            }
            return Ok(Some((value, key, work)));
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

/// Checks for a due collection on every round and yields every `TIER_UP_BACK_EDGES` rounds so V8
/// can replace the interpreter loop with optimized code.
#[inline(always)]
fn count_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> ReturnOutcome {
    const _: () = assert!(TIER_UP_BACK_EDGES.is_power_of_two());
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    vm.tier_up.rounds = rounds;
    if (rounds & (TIER_UP_BACK_EDGES - 1)) != 0 && vm.heap.call_limit() != 0 {
        return ReturnOutcome::Rewound;
    }
    count_round_slow(vm, host, rounds)
}

#[cold]
#[inline(never)]
fn count_round_slow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, rounds: u32) -> ReturnOutcome {
    vm.safe_point(host);
    if !rounds.is_multiple_of(TIER_UP_BACK_EDGES) {
        return ReturnOutcome::Resumed;
    }
    vm.tier_up_yields = vm.tier_up_yields.saturating_add(1);
    ReturnOutcome::Yield
}
