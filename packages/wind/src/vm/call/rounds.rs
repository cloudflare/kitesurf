// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs built-ins that call a function for each element in the current interpreter loop. Most of
//! these functions are shorter than the way into a nested loop and back, which each call took.

use alloc::vec;
use alloc::vec::Vec;

use crate::builtins::array::{makes_plain_arrays, present_at, value_at};
use crate::builtins::charge_dense_growth;
use crate::compiler::bytecode::{Entry, WIDE_SLOT_BASE};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, Heap, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::super::frame::{
    CallFrame, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH, NO_RESULT, PendingCompletion,
};
use super::super::packed::Packed;
use super::super::{
    CallOutcome, ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, OpResult, ReturnOutcome,
    TIER_UP_BACK_EDGES, Vm, exception, ops, upvalue,
};
use super::callback::{constant_receiver, missing_code};
use super::start::{Place, find_plain, push, rewind_known};
use super::{fail_call, pop_frame_cleanup};

#[cfg(test)]
mod tests;
mod extra;
#[cfg(test)]
mod extra_tests;

#[inline]
pub(super) fn enter_fast_round(vm: &Vm) -> Option<u32> {
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return None;
    }
    Some(rounds)
}

/// Counts one fast round and reserves one unit of work, returning the round count and the fuel
/// left, or `None` when the round must take the slow path.
#[inline(always)]
pub(super) fn fast_round_fuel(vm: &Vm) -> Option<(u32, Option<u64>)> {
    let rounds = enter_fast_round(vm)?;
    let next_fuel = if vm.fuel == u64::MAX {
        None
    } else if vm.fuel <= 1 {
        return None;
    } else {
        Some(vm.fuel - 1)
    };
    Some((rounds, next_fuel))
}

/// Records the round count and reserved fuel of a fast round.
#[inline(always)]
pub(super) fn commit_round(
    tier_up: &mut crate::vm::TierUpState,
    fuel: &mut u64,
    rounds: u32,
    next_fuel: Option<u64>,
) {
    tier_up.rounds = rounds;
    if let Some(left) = next_fuel {
        *fuel = left;
    }
}

#[cfg(test)]
#[inline]
pub(super) fn poison_unwritten(regs: &mut [Value], from: usize, to: usize) {
    if let Some(unwritten) = regs.get_mut(from..to) {
        unwritten.fill(Value::from_i32(-559_038_737));
    }
}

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
    pub(super) const ARRAY_FROM: Self = Self(110);

    pub(super) const fn number(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub(super) fn of(shortcut: u32) -> Option<Self> {
        matches!(shortcut, 67..=76 | 110).then_some(Self(shortcut))
    }

    #[inline(always)]
    fn to_index(self) -> u64 {
        if self == Self::ARRAY_FROM {
            10
        } else {
            u64::from(self.0 - Self::FOR_EACH.0)
        }
    }

    /// Whether this visits a map or a set. Those have no fixed end, because they also visit what
    /// the function adds.
    fn visits_entries(self) -> bool {
        matches!(self, Self::FOR_EACH_ENTRY | Self::FOR_EACH_MEMBER)
    }

    /// Whether a hole counts as an element that is undefined. The other methods ask first if
    /// there is an element, which is a second access to pay for.
    fn reads_holes(self) -> bool {
        matches!(self, Self::FIND | Self::FIND_INDEX | Self::ARRAY_FROM)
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

const POS_MASK: u32 = (1 << 21) - 1;
const END_SHIFT: u32 = 21;
const METHOD_SHIFT: u32 = 42;
const WRITE_ARGC_SHIFT: u32 = 46;
const FLAG_SLOW_ONLY: u64 = 1 << 49;
const FLAG_NEEDS_ELEM: u64 = 1 << 50;
const FLAG_HAS_ACTION: u64 = 1 << 51;
const FLAG_CHECK_BOOL: u64 = 1 << 52;
const FLAG_READS_HOLES: u64 = 1 << 53;
const FLAG_EXPECT_TRUE: u64 = 1 << 54;
const FLAG_ENTRIES: u64 = 1 << 56;
const FLAG_ARRAY_FROM: u64 = 1 << 57;
const FLAG_MAP_ENTRY: u64 = 1 << 58;

const _: () = assert!(crate::builtins::MAX_DENSE_ARRAY_LEN < POS_MASK);
const _: () = assert!(FLAG_READS_HOLES >> 50 == ELEMENT_ACCESS_WORK);
#[inline(always)]
fn pack_state(method: Method, end: u32, write_argc: usize, slow_only: bool) -> Value {
    let idx = method.to_index();
    let mut bits = (u64::from(end) << END_SHIFT)
        | (idx << METHOD_SHIFT)
        | ((write_argc as u64) << WRITE_ARGC_SHIFT);
    if slow_only {
        bits |= FLAG_SLOW_ONLY;
    }
    if method.needs_element() {
        bits |= FLAG_NEEDS_ELEM;
    }
    if matches!(
        method,
        Method::MAP | Method::FILTER | Method::REDUCE | Method::ARRAY_FROM
    ) {
        bits |= FLAG_HAS_ACTION;
    }
    if matches!(
        method,
        Method::FIND | Method::FIND_INDEX | Method::SOME | Method::EVERY | Method::FILTER
    ) {
        bits |= FLAG_CHECK_BOOL;
    }
    if method.reads_holes() {
        bits |= FLAG_READS_HOLES;
    }
    if method == Method::EVERY {
        bits |= FLAG_EXPECT_TRUE;
    }
    if method.visits_entries() {
        bits |= FLAG_ENTRIES;
    }
    if method == Method::FOR_EACH_ENTRY {
        bits |= FLAG_MAP_ENTRY;
    }
    if method == Method::ARRAY_FROM {
        bits |= FLAG_ARRAY_FROM;
    }
    Value::from_bits(bits)
}
#[inline(always)]
fn next_pos_of(packed: u64) -> u32 {
    (packed as u32) & POS_MASK
}
#[inline(always)]
fn end_of(packed: u64) -> u32 {
    ((packed >> END_SHIFT) as u32) & POS_MASK
}
#[inline(always)]
fn write_argc_of(packed: u64) -> usize {
    ((packed >> WRITE_ARGC_SHIFT) & 0x7) as usize
}
const ELEM_ID_MASK: u32 = (1 << 24) - 1;

#[inline(always)]
fn pack_elems(result_raw: u32, src_raw: u32) -> Value {
    let result = if result_raw <= ELEM_ID_MASK {
        result_raw
    } else {
        0
    };
    let src = if src_raw <= ELEM_ID_MASK { src_raw } else { 0 };
    Value::from_bits(u64::from(result) | (u64::from(src) << 24))
}

#[inline(always)]
fn pack_params_epoch(params: usize, detach_epoch: u32) -> Value {
    let clamped = params.min(usize::from(u16::MAX)) as u16;
    Value::from_bits(u64::from(clamped) | (u64::from(detach_epoch) << 16))
}

#[inline(always)]
fn params_of(end_word: Value) -> usize {
    usize::from(end_word.to_bits() as u16)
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
    if method == Method::ARRAY_FROM {
        return extra::start_array_from(vm, host, window, a, argc, instr_pc, resume_pc);
    }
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
    let max_argc = if method == Method::REDUCE { 4 } else { 3 };
    let params = entry.parameters();
    let write_argc = if entry.has(Entry::READS_EXTRA_ARGS) {
        max_argc
    } else {
        params.min(max_argc)
    };
    let param_word = Value::from_i32(params.min(usize::from(u16::MAX)) as i32);
    let (packed, position, end_word, result, element) = if method.visits_entries() {
        match extra::start_entries(vm, method, object, write_argc, params > max_argc) {
            extra::EntryStart::Empty => return Value::UNDEFINED.to_bits(),
            extra::EntryStart::Fallback => return Value::EMPTY.to_bits(),
            extra::EntryStart::Run(packed, position, result, element) => {
                (packed, position, param_word, result, element)
            }
        }
    } else {
        let Some(length) = dense_length(vm, object) else {
            return Value::EMPTY.to_bits();
        };
        let (result, result_raw) = match method {
            Method::MAP => match new_round_list(vm, source, length) {
                Some(list) => (list, 0),
                None => return Value::EMPTY.to_bits(),
            },
            Method::FILTER => match new_round_list(vm, source, 0) {
                Some(list) => (list, 0),
                None => return Value::EMPTY.to_bits(),
            },
            Method::REDUCE => (extra.unwrap_or(Value::EMPTY), 0),
            _ => (Value::UNDEFINED, 0),
        };
        let src_raw = vm.heap.elements_of(object).map_or(0, ElementsId::raw);
        let end_word = pack_params_epoch(params, vm.heap.elements.detach_epoch());
        (
            pack_state(method, length, write_argc, params > max_argc),
            pack_elems(result_raw, src_raw),
            end_word,
            result,
            Value::UNDEFINED,
        )
    };
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    *state(vm, window) = [
        packed, source, callback, this, position, end_word, result, element,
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
/// Allocates an empty plain result array so storage kind waits for the first actual output.
/// Avoids speculative allocations on empty filters and mismatched-kind map results.
fn new_round_list(vm: &mut Vm, source: Value, charge_len: u32) -> Option<Value> {
    if !makes_plain_arrays(vm, source) {
        return None;
    }
    if charge_len > 1024 {
        charge_dense_growth(vm, u64::from(charge_len)).ok()?;
    }
    Some(crate::vm::new_array(vm, ElementsKind::Empty))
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
    if frame.flags() & (FRAME_IS_ROUND | FRAME_IS_INVOKE) != FRAME_IS_ROUND {
        return None;
    }
    let (reg_base, has_cold) = (frame.reg_base(), frame.has_cold());
    Some(go_on(vm, host, reg_base, has_cold, value))
}
#[inline(always)]
fn charge_round(fuel: &mut u64, remainder: &mut u64, packed: u64) -> bool {
    if *fuel == u64::MAX {
        return true;
    }
    let work =
        (NATIVE_WORK_PER_STEP + 2 * ELEMENT_ACCESS_WORK) - ((packed >> 50) & ELEMENT_ACCESS_WORK);
    let total = remainder.wrapping_add(work);
    let steps = total / NATIVE_WORK_PER_STEP;
    if *fuel <= steps {
        return false;
    }
    *fuel -= steps;
    *remainder = total & (NATIVE_WORK_PER_STEP - 1);
    true
}
/// Writes the round callback's arguments at `args` for callbacks that take up to three.
#[inline(always)]
fn write_args(args: &mut [Value], write_argc: usize, elem: Value, key: Value, source: Value) {
    if write_argc == 1 {
        if let Some([_, a1]) = args.first_chunk_mut::<2>() {
            *a1 = elem;
        }
        return;
    }
    match write_argc {
        0 => {}
        2 => {
            if let Some([_, a1, a2]) = args.first_chunk_mut::<3>() {
                *a1 = elem;
                *a2 = key;
            }
        }
        _ => {
            if let Some([_, a1, a2, a3]) = args.first_chunk_mut::<4>() {
                *a1 = elem;
                *a2 = key;
                *a3 = source;
            }
        }
    }
}
/// Writes dense-array callback arguments lazily so single-arg callbacks skip index boxing.
/// Defers loading the source register until three arguments are actually requested.
#[inline(always)]
fn write_indexed_args(st: &State, args: &mut [Value], write_argc: usize, elem: Value, pos: u32) {
    if write_argc == 1 {
        if let Some([_, a1]) = args.first_chunk_mut::<2>() {
            *a1 = elem;
        }
        return;
    }
    if write_argc == 2
        && let Some([_, a1, a2]) = args.first_chunk_mut::<3>()
    {
        *a1 = elem;
        *a2 = Value::from_i32(pos as i32);
    } else if write_argc >= 3
        && let Some([_, a1, a2, a3]) = args.first_chunk_mut::<4>()
    {
        *a1 = elem;
        *a2 = Value::from_i32(pos as i32);
        *a3 = st[SOURCE];
    }
}

#[inline(always)]
fn write_reduce_args(
    st: &State,
    args: &mut [Value],
    write_argc: usize,
    acc: Value,
    elem: Value,
    pos: u32,
) {
    if write_argc == 2 {
        if let Some([_, a1, a2]) = args.first_chunk_mut::<3>() {
            *a1 = acc;
            *a2 = elem;
        }
        return;
    }
    if write_argc == 3
        && let Some([_, a1, a2, a3]) = args.first_chunk_mut::<4>()
    {
        *a1 = acc;
        *a2 = elem;
        *a3 = Value::from_i32(pos as i32);
    } else if write_argc >= 4
        && let Some([_, a1, a2, a3, a4]) = args.first_chunk_mut::<5>()
    {
        *a1 = acc;
        *a2 = elem;
        *a3 = Value::from_i32(pos as i32);
        *a4 = st[SOURCE];
    } else if write_argc == 1
        && let Some([_, a1]) = args.first_chunk_mut::<2>()
    {
        *a1 = acc;
    }
}
#[inline(always)]
fn finish_step_test(vm: &mut Vm, window: usize, write_argc: usize) {
    #[cfg(test)]
    {
        let params = params_of(state(vm, window)[END]);
        rewind_known(vm, write_argc, params);
    }
    let _ = (vm, window, write_argc);
}

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_dense -> (step_fast_slot, step_fast_slow, step_fast_body)(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_action -> (step_action_slot, step_action_slow, step_action_body)(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

pub(super) use extra::step_fast;

/// Steps actionless dense-array rounds (`forEach`, `find`, `findIndex`, `some`, `every`) in place.
/// Dispatched via `ret_dst` so action methods never enter this function or add register spills.
#[inline(always)]
fn step_fast_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let Some(window) = (reg_base as usize).checked_sub(STATE) else {
        return false;
    };
    let Some(rounds) = enter_fast_round(vm) else {
        return false;
    };
    let Some(tail) = vm.regs.get_mut(window..) else {
        return false;
    };
    let Some((st, args)) = tail.split_first_chunk_mut::<STATE>() else {
        return false;
    };
    let packed = st[METHOD].to_bits();
    if packed & FLAG_SLOW_ONLY != 0 {
        return false;
    }
    if packed & FLAG_CHECK_BOOL != 0 {
        let want = Value::FALSE.to_bits() | ((packed >> 54) & 1);
        if value.to_bits() != want {
            return false;
        }
    }
    let next_pos = next_pos_of(packed);
    if next_pos >= end_of(packed) {
        return false;
    }
    let write_argc = write_argc_of(packed);
    if args.len() <= write_argc || vm.open_upvals_top > reg_base {
        return false;
    }
    let saved_epoch = (st[END].to_bits() >> 16) as u32;
    if vm.heap.elements.detach_epoch() != saved_epoch {
        return false;
    }
    let src_elems = ((st[POSITION].to_bits() >> 24) as u32) & ELEM_ID_MASK;
    let Some(elem) = vm.heap.elements.get_dense_elem_raw(src_elems, next_pos) else {
        return false;
    };
    if !charge_round(&mut vm.fuel, &mut vm.work_remainder, packed) {
        return false;
    }
    vm.tier_up.rounds = rounds;
    st[METHOD] = Value::from_bits(packed + 1);
    if packed & FLAG_NEEDS_ELEM != 0 {
        st[ELEMENT] = elem;
    }
    write_indexed_args(st, args, write_argc, elem, next_pos);
    finish_step_test(vm, window, write_argc);
    true
}

/// Steps dense-array rounds that accumulate or collect results (`reduce`, `map`, `filter`).
/// Keeping them separate avoids spilling registers onto the actionless round fast path.
#[inline(always)]
fn step_action_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let Some(window) = (reg_base as usize).checked_sub(STATE) else {
        return false;
    };
    let Some(rounds) = enter_fast_round(vm) else {
        return false;
    };
    let Some(tail) = vm.regs.get_mut(window..) else {
        return false;
    };
    let Some((st, args)) = tail.split_first_chunk_mut::<STATE>() else {
        return false;
    };
    let packed = st[METHOD].to_bits();
    if packed & FLAG_SLOW_ONLY != 0 || (packed & FLAG_CHECK_BOOL != 0 && !value.is_bool()) {
        return false;
    }
    let next_pos = next_pos_of(packed);
    if next_pos >= end_of(packed) {
        return false;
    }
    let write_argc = write_argc_of(packed);
    if args.len() <= write_argc || vm.open_upvals_top > reg_base {
        return false;
    }
    let saved_epoch = (st[END].to_bits() >> 16) as u32;
    if vm.heap.elements.detach_epoch() != saved_epoch {
        return false;
    }
    let src_elems = ((st[POSITION].to_bits() >> 24) as u32) & ELEM_ID_MASK;
    let Some(elem) = vm.heap.elements.get_dense_elem_raw(src_elems, next_pos) else {
        return false;
    };
    if !charge_round(&mut vm.fuel, &mut vm.work_remainder, packed) {
        return false;
    }
    vm.tier_up.rounds = rounds;
    st[METHOD] = Value::from_bits(packed + 1);
    let method = extra::method_of_round(packed);
    if method == Method::REDUCE {
        st[RESULT] = value;
        write_reduce_args(st, args, write_argc, value, elem, next_pos);
        finish_step_test(vm, window, write_argc);
        return true;
    }
    let prev_elem = st[ELEMENT];
    let is_map = method == Method::MAP;
    if !is_map {
        st[ELEMENT] = elem;
    }
    write_indexed_args(st, args, write_argc, elem, next_pos);
    let result_elems = (st[POSITION].to_bits() as u32) & ELEM_ID_MASK;
    finish_step_test(vm, window, write_argc);
    let (item, expect_len) = if is_map {
        (value, next_pos - 1)
    } else if value.to_bits() == Value::TRUE.to_bits() {
        (prev_elem, u32::MAX)
    } else {
        return true;
    };
    if vm
        .heap
        .elements
        .push_round_i32(result_elems, expect_len, item)
    {
        return true;
    }
    finish_round_store(vm, reg_base, item)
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
    let packed = regs[METHOD].to_bits();
    let method = extra::method_of_round(packed);
    let write_argc = write_argc_of(packed);
    let params = params_of(regs[END]);
    if method.visits_entries() {
        return go_on_slow(vm, host, window, true);
    }
    let pos = (next_pos_of(packed) as i32) - 1;
    let source = regs[SOURCE];
    let result = regs[RESULT];
    let element = regs[ELEMENT];
    if method == Method::REDUCE {
        regs[RESULT] = value;
    }
    if let Some(done) = judge_fast(
        vm,
        window,
        method,
        pos,
        end_of(packed),
        value,
        result,
        element,
    ) {
        return finish_early(vm, window, done);
    }
    let next_pos = next_pos_of(packed);
    if next_pos >= end_of(packed) {
        return finish_end(vm, window, method);
    }
    let Some(elem) = extra::go_on_elem(vm, window, source, packed, next_pos) else {
        return go_on_slow(vm, host, window, true);
    };
    if let Err(error) = charge_work(vm, NATIVE_WORK_PER_STEP + method.element_work()) {
        return fail_running(vm, error);
    }
    if packed & FLAG_ARRAY_FROM == 0 {
        let src_raw = source
            .as_object()
            .and_then(|id| vm.heap.elements_of(id))
            .map_or(0, ElementsId::raw);
        let detach_epoch = vm.heap.elements.detach_epoch();
        if let Some((regs, args)) = vm
            .regs
            .get_mut(window..)
            .and_then(|tail| tail.split_first_chunk_mut::<STATE>())
        {
            regs[METHOD] = Value::from_bits(packed + 1);
            if method.needs_element() {
                regs[ELEMENT] = elem;
            }
            let result_raw = (regs[POSITION].to_bits() as u32) & ELEM_ID_MASK;
            regs[POSITION] = pack_elems(result_raw, src_raw);
            regs[END] = pack_params_epoch(params, detach_epoch);
            if method == Method::REDUCE {
                write_reduce_args(regs, args, write_argc, value, elem, next_pos);
            } else {
                write_indexed_args(regs, args, write_argc, elem, next_pos);
            }
        }
    } else if let Some((regs, args)) = vm
        .regs
        .get_mut(window..)
        .and_then(|tail| tail.split_first_chunk_mut::<STATE>())
    {
        regs[METHOD] = Value::from_bits(packed + 1);
        write_indexed_args(regs, args, write_argc, elem, next_pos);
    }
    rewind_known(vm, write_argc, params);
    count_round(vm, host)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn judge_fast(
    vm: &mut Vm,
    window: usize,
    method: Method,
    pos: i32,
    end: u32,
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
            let result_raw = (state(vm, window)[POSITION].to_bits() as u32) & ELEM_ID_MASK;
            let index = pos as u32;
            if !vm.heap.elements.push_round_i32(result_raw, index, value)
                && !vm.heap.elements.store_round_other(result_raw, index, value)
            {
                store_map_slow(vm, window, result, index, end, value);
            }
            None
        }
        Method::ARRAY_FROM => {
            let result_raw = (state(vm, window)[END].to_bits() >> 16) as u32;
            let index = pos as u32;
            if !vm.heap.elements.push_round_i32(result_raw, index, value)
                && !vm.heap.elements.store_round_other(result_raw, index, value)
            {
                store_map_slow(vm, window, result, index, end, value);
            }
            None
        }
        Method::FILTER => {
            if is_truthy(vm, value) {
                let result_raw = (state(vm, window)[POSITION].to_bits() as u32) & ELEM_ID_MASK;
                if !vm
                    .heap
                    .elements
                    .push_round_i32(result_raw, u32::MAX, element)
                    && !vm.heap.elements.push_round_other(result_raw, element)
                {
                    append_filter_slow(vm, window, result, pos as u32, end, element);
                }
            }
            None
        }
        _ => None,
    }
}
/// Reads an existing element directly without a cross-module call. Holes and out-of-bounds
/// indices return `None` so the caller falls back to the full lookup path.
#[inline(always)]
fn dense_element(heap: &Heap, array: ObjectId, index: u32) -> Option<Value> {
    let elements = heap.elements_of(array)?;
    match heap.elements.get(elements)? {
        ElementsKind::PackedI32(data) => data.get(index as usize).map(|&v| Value::from_i32(v)),
        ElementsKind::PackedValues(data) => {
            data.get(index as usize).copied().filter(|v| !v.is_empty())
        }
        ElementsKind::PackedF64(data) => data.get(index as usize).map(|&v| Value::from_f64(v)),
        ElementsKind::InlineI32 { len, data } => ElementsKind::inline_i32_slice(*len, data)
            .get(index as usize)
            .map(|&v| Value::from_i32(v)),
        ElementsKind::InlineValue(value) => (index == 0).then_some(*value),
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
    let window = frame.reg_base() as usize - STATE;
    let regs = state(vm, window);
    let packed = regs[METHOD].to_bits();
    let method = extra::method_of_round(packed);
    let pos = (next_pos_of(packed) as i32) - 1;
    let result = regs[RESULT];
    let element = regs[ELEMENT];
    if method == Method::REDUCE {
        regs[RESULT] = value;
    }
    if !method.visits_entries()
        && let Some(done) = judge_fast(
            vm,
            window,
            method,
            pos,
            end_of(packed),
            value,
            result,
            element,
        )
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

#[inline(always)]
fn set_result_elem_raw(vm: &mut Vm, window: usize, elem_raw: u32) {
    let regs = state(vm, window);
    let src_raw = ((regs[POSITION].to_bits() >> 24) as u32) & ELEM_ID_MASK;
    regs[POSITION] = pack_elems(elem_raw, src_raw);
}

/// Handles non-`i32`, inline, and first-element round stores via the cached `ElementsId`.
/// Avoids `#[cold]` placement and `Heap::cells` lookups for string/object map and filter loops.
#[inline(never)]
fn finish_round_store(vm: &mut Vm, reg_base: u32, item: Value) -> bool {
    let window = reg_base as usize - STATE;
    let regs = state(vm, window);
    let packed = regs[METHOD].to_bits();
    let result_raw = (regs[POSITION].to_bits() as u32) & ELEM_ID_MASK;
    let result = regs[RESULT];
    let method = extra::method_of_round(packed);
    if method == Method::MAP {
        let index = next_pos_of(packed) - 2;
        if vm.heap.elements.store_round_other(result_raw, index, item) {
            return true;
        }
        store_map_slow(vm, window, result, index, end_of(packed), item);
    } else {
        if vm.heap.elements.push_round_other(result_raw, item) {
            return true;
        }
        let pos = next_pos_of(packed) - 2;
        append_filter_slow(vm, window, result, pos, end_of(packed), item);
    }
    true
}

/// Handles first-element, non-`i32`, inline, and promoted `Array.from` stores via the cached id.
/// Three-argument tail call keeps `step_special_slot` free of spills on both native and Wasm.
#[inline(never)]
fn finish_array_from_store(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let window = reg_base as usize - STATE;
    let regs = state(vm, window);
    let packed = regs[METHOD].to_bits();
    let result_raw = (regs[END].to_bits() >> 16) as u32;
    let result = regs[RESULT];
    let index = next_pos_of(packed) - 2;
    if vm.heap.elements.store_round_other(result_raw, index, value) {
        return true;
    }
    store_map_slow(vm, window, result, index, end_of(packed), value);
    true
}

/// Lazily allocates a map result buffer matching the first callback output and caches its id.
/// Delegates mid-loop kind promotions and hole widening to the cold promotion helper.
#[inline(never)]
fn store_map_slow(vm: &mut Vm, window: usize, list: Value, index: u32, end: u32, value: Value) {
    let Some(id) = list.as_object() else {
        return;
    };
    if let Some(elements) = vm.heap.elements_of(id) {
        store_map_promote(&mut vm.heap, elements, index, end, value);
        return;
    }
    let pos = index as usize;
    let total = end as usize;
    let kind = if pos == 0 && value.is_i32() {
        if total <= 3 {
            ElementsKind::InlineI32 {
                len: 1,
                data: [value.as_i32_unchecked(), 0, 0],
            }
        } else {
            let bytes = total.saturating_mul(core::mem::size_of::<i32>());
            if bytes >= 128 * 1024 {
                vm.heap.ensure_room_below(bytes);
            }
            let mut data = Vec::new();
            if data.try_reserve_exact(total).is_err() {
                return;
            }
            data.push(value.as_i32_unchecked());
            ElementsKind::PackedI32(data)
        }
    } else if pos == 0 && total == 1 && !value.is_empty() {
        ElementsKind::InlineValue(value)
    } else if pos == 0 && value.is_number() {
        let bytes = total.saturating_mul(core::mem::size_of::<f64>());
        if bytes >= 128 * 1024 {
            vm.heap.ensure_room_below(bytes);
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(total).is_err() {
            return;
        }
        data.push(value.as_f64().unwrap_or(f64::NAN));
        ElementsKind::PackedF64(data)
    } else {
        let bytes = total.saturating_mul(core::mem::size_of::<Value>());
        if bytes >= 128 * 1024 {
            vm.heap.ensure_room_below(bytes);
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(total).is_err() {
            return;
        }
        out.resize(total, Value::EMPTY);
        if let Some(slot) = out.get_mut(pos) {
            *slot = value;
        }
        ElementsKind::PackedValues(out)
    };
    let elements = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    let regs = state(vm, window);
    if regs[METHOD].to_bits() & FLAG_ARRAY_FROM != 0 {
        regs[END] = pack_params_epoch(params_of(regs[END]), elements.raw());
    } else {
        let src_raw = ((regs[POSITION].to_bits() >> 24) as u32) & ELEM_ID_MASK;
        regs[POSITION] = pack_elems(elements.raw(), src_raw);
    }
}

#[cold]
#[inline(never)]
fn store_map_promote(heap: &mut Heap, elements: ElementsId, index: u32, end: u32, value: Value) {
    if heap.elements.push_round_i32(elements.raw(), index, value)
        || heap
            .elements
            .store_round_other(elements.raw(), index, value)
    {
        return;
    }
    let pos = index as usize;
    let total = end as usize;
    if total >= 16384
        && matches!(
            heap.elements.get(elements),
            Some(ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_))
        )
    {
        let need = total.saturating_mul(core::mem::size_of::<Value>());
        heap.ensure_room_below(need);
    }
    heap.elements.with_mut(elements, |kind| match kind {
        ElementsKind::InlineI32 { len, data }
            if value.is_i32() && usize::from(*len) == pos && *len < 3 =>
        {
            data[pos] = value.as_i32_unchecked();
            *len += 1;
        }
        ElementsKind::PackedI32(data)
            if value.is_i32() && data.len() == pos && pos < data.capacity() =>
        {
            data.push(value.as_i32_unchecked());
        }
        ElementsKind::PackedF64(data)
            if value.is_number() && data.len() == pos && pos < data.capacity() =>
        {
            data.push(value.as_f64().unwrap_or(f64::NAN));
        }
        ElementsKind::PackedValues(values) => {
            if let Some(slot) = values.get_mut(pos) {
                *slot = value;
            }
        }
        ElementsKind::InlineI32 { len, data } if value.is_number() && usize::from(*len) == pos => {
            let mut out = Vec::with_capacity(total);
            for &v in ElementsKind::inline_i32_slice(*len, data) {
                out.push(f64::from(v));
            }
            out.push(value.as_f64().unwrap_or(f64::NAN));
            *kind = ElementsKind::PackedF64(out);
        }
        ElementsKind::PackedI32(data) if value.is_number() && data.len() == pos => {
            let mut out = Vec::with_capacity(total);
            for &v in data.iter() {
                out.push(f64::from(v));
            }
            out.push(value.as_f64().unwrap_or(f64::NAN));
            *kind = ElementsKind::PackedF64(out);
        }
        ElementsKind::InlineI32 { len, data } => {
            let mut out = vec![Value::EMPTY; total];
            for (dst, &v) in out
                .iter_mut()
                .zip(ElementsKind::inline_i32_slice(*len, data))
            {
                *dst = Value::from_i32(v);
            }
            if let Some(slot) = out.get_mut(pos) {
                *slot = value;
            }
            *kind = ElementsKind::PackedValues(out);
        }
        ElementsKind::PackedI32(data) => {
            let mut out = vec![Value::EMPTY; total];
            for (dst, &v) in out.iter_mut().zip(data.iter()) {
                *dst = Value::from_i32(v);
            }
            if let Some(slot) = out.get_mut(pos) {
                *slot = value;
            }
            *kind = ElementsKind::PackedValues(out);
        }
        ElementsKind::PackedF64(data) => {
            let mut out = vec![Value::EMPTY; total];
            for (dst, &v) in out.iter_mut().zip(data.iter()) {
                *dst = Value::from_f64(v);
            }
            if let Some(slot) = out.get_mut(pos) {
                *slot = value;
            }
            *kind = ElementsKind::PackedValues(out);
        }
        _ => {}
    });
}

/// Lazily initializes a filter result on the first kept element using inline storage when tiny.
/// Preallocates up to 4 KiB for larger remaining tails and caches the `ElementsId` for hot loops.
#[inline(never)]
fn append_filter_slow(vm: &mut Vm, window: usize, list: Value, pos: u32, end: u32, value: Value) {
    let Some(id) = list.as_object() else {
        return;
    };
    if let Some(elements) = vm.heap.elements_of(id) {
        vm.heap.push_element(elements, value);
        return;
    }
    let remaining = end.saturating_sub(pos) as usize;
    let kind = if value.is_i32() {
        if remaining <= 4 {
            ElementsKind::InlineI32 {
                len: 1,
                data: [value.as_i32_unchecked(), 0, 0],
            }
        } else {
            let cap = remaining.min(1024);
            let mut data = Vec::new();
            if data.try_reserve_exact(cap).is_ok() {
                data.push(value.as_i32_unchecked());
                ElementsKind::PackedI32(data)
            } else {
                ElementsKind::InlineI32 {
                    len: 1,
                    data: [value.as_i32_unchecked(), 0, 0],
                }
            }
        }
    } else if value.is_number() {
        if remaining <= 1 {
            ElementsKind::InlineValue(value)
        } else {
            let cap = remaining.min(512);
            let mut data = Vec::new();
            if data.try_reserve_exact(cap).is_ok() {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                ElementsKind::PackedF64(data)
            } else {
                ElementsKind::InlineValue(value)
            }
        }
    } else if remaining <= 4 && !value.is_empty() {
        ElementsKind::InlineValue(value)
    } else {
        let cap = remaining.min(512);
        let mut data = Vec::new();
        if data.try_reserve_exact(cap).is_ok() {
            data.push(value);
            ElementsKind::PackedValues(data)
        } else {
            ElementsKind::InlineValue(value)
        }
    };
    let elements = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    set_result_elem_raw(vm, window, elements.raw());
}

fn drop_empty_elements(vm: &mut Vm, id: ObjectId, elements: ElementsId) {
    let mut header = vm.heap.header(id);
    header.elements = None;
    vm.heap.set_header(id, &header);
    vm.heap.elements.free(elements);
}

/// Finalizes the result array's representation, skipping repacking when already dense and typed.
/// Frees empty filter buffers and pads map results with trailing holes to the original length.
fn pack(vm: &mut Vm, list: Value, method: Method, end: u32) {
    let Some(id) = list.as_object() else {
        return;
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        if method == Method::MAP && end > 0 {
            let total = end as usize;
            let bytes = total.saturating_mul(core::mem::size_of::<Value>());
            if bytes >= 128 * 1024 {
                vm.heap.ensure_room_below(bytes);
            }
            let elements = vm
                .heap
                .alloc_elements(ElementsKind::PackedValues(vec![Value::EMPTY; total]));
            let mut header = vm.heap.header(id);
            header.elements = Some(elements);
            vm.heap.set_header(id, &header);
        }
        return;
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return;
    };
    if method == Method::FILTER {
        match kind {
            ElementsKind::Empty | ElementsKind::InlineI32 { len: 0, .. } => {
                drop_empty_elements(vm, id, elements);
            }
            ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => {}
            ElementsKind::PackedI32(data) if data.is_empty() => {
                drop_empty_elements(vm, id, elements);
            }
            ElementsKind::PackedI32(data) if data.len() <= 3 => {
                let mut inline = [0i32; 3];
                let len = data.len() as u8;
                inline[..data.len()].copy_from_slice(data);
                vm.heap.elements.with_mut(elements, |slot| {
                    *slot = ElementsKind::InlineI32 { len, data: inline };
                });
            }
            ElementsKind::PackedI32(data)
                if data.capacity() > 64 && data.len() * 4 < data.capacity() =>
            {
                vm.heap.elements.with_mut(elements, |slot| {
                    if let ElementsKind::PackedI32(vec) = slot {
                        vec.shrink_to_fit();
                    }
                });
            }
            ElementsKind::PackedI32(_) => {}
            ElementsKind::PackedF64(data) if data.is_empty() => {
                drop_empty_elements(vm, id, elements);
            }
            ElementsKind::PackedF64(data) if data.len() == 1 => {
                let v = Value::from_f64(data[0]);
                vm.heap.elements.with_mut(elements, |slot| {
                    *slot = ElementsKind::InlineValue(v);
                });
            }
            ElementsKind::PackedF64(data)
                if data.capacity() > 64 && data.len() * 4 < data.capacity() =>
            {
                vm.heap.elements.with_mut(elements, |slot| {
                    if let ElementsKind::PackedF64(vec) = slot {
                        vec.shrink_to_fit();
                    }
                });
            }
            ElementsKind::PackedF64(_) => {}
            ElementsKind::PackedValues(values) if values.is_empty() => {
                drop_empty_elements(vm, id, elements);
            }
            ElementsKind::PackedValues(values) if values.len() == 1 => {
                let v = values[0];
                if v.is_i32() {
                    vm.heap.elements.with_mut(elements, |slot| {
                        *slot = ElementsKind::InlineI32 {
                            len: 1,
                            data: [v.as_i32_unchecked(), 0, 0],
                        };
                    });
                } else if !v.is_empty() {
                    vm.heap.elements.with_mut(elements, |slot| {
                        *slot = ElementsKind::InlineValue(v);
                    });
                }
            }
            ElementsKind::PackedValues(values)
                if values.capacity() > 64 && values.len() * 4 < values.capacity() =>
            {
                vm.heap.elements.with_mut(elements, |slot| {
                    if let ElementsKind::PackedValues(vec) = slot {
                        vec.shrink_to_fit();
                    }
                });
            }
            ElementsKind::PackedValues(_) | ElementsKind::Sparse(_) => {}
        }
        return;
    }
    let total = end as usize;
    match kind {
        ElementsKind::InlineI32 { len, .. } if usize::from(*len) == total => {}
        ElementsKind::InlineValue(_) if total == 1 => {}
        ElementsKind::PackedI32(data) if data.len() == total => {
            if total <= 3 {
                let mut inline = [0i32; 3];
                inline[..total].copy_from_slice(data);
                vm.heap.elements.with_mut(elements, |slot| {
                    *slot = ElementsKind::InlineI32 {
                        len: total as u8,
                        data: inline,
                    };
                });
            }
        }
        ElementsKind::PackedF64(data) if data.len() == total => {
            if total == 1 {
                let v = Value::from_f64(data[0]);
                vm.heap.elements.with_mut(elements, |slot| {
                    *slot = ElementsKind::InlineValue(v);
                });
            }
        }
        ElementsKind::InlineI32 { .. }
        | ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_) => {
            let bytes = total.saturating_mul(core::mem::size_of::<Value>());
            if bytes >= 128 * 1024 {
                vm.heap.ensure_room_below(bytes);
            }
            vm.heap.elements.with_mut(elements, |slot| {
                let mut out = vec![Value::EMPTY; total];
                match slot {
                    ElementsKind::InlineI32 { len, data } => {
                        for (dst, &v) in out
                            .iter_mut()
                            .zip(ElementsKind::inline_i32_slice(*len, data))
                        {
                            *dst = Value::from_i32(v);
                        }
                    }
                    ElementsKind::PackedI32(data) => {
                        for (dst, &v) in out.iter_mut().zip(data.iter()) {
                            *dst = Value::from_i32(v);
                        }
                    }
                    ElementsKind::PackedF64(data) => {
                        for (dst, &v) in out.iter_mut().zip(data.iter()) {
                            *dst = Value::from_f64(v);
                        }
                    }
                    _ => return,
                }
                *slot = ElementsKind::PackedValues(out);
            });
        }
        _ => {}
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
    let packed = regs[METHOD].to_bits();
    let method = extra::method_of_round(packed);
    let write_argc = write_argc_of(packed);
    let params = params_of(regs[END]);
    let (source, this) = (regs[SOURCE], regs[THIS]);
    let (value, key, work) = loop {
        let item = if method.visits_entries() {
            extra::next_entry(vm, window, method, source).map(|(value, key)| (value, key, 0))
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
    let ret_dst = if method.to_index() >= 8 {
        NO_RESULT | 1
    } else if packed & FLAG_HAS_ACTION != 0 {
        NO_RESULT | 2
    } else {
        NO_RESULT
    };
    let args = if method == Method::REDUCE {
        let so_far = state(vm, window)[RESULT];
        call(vm, window, *running, write_argc, params, ret_dst)?;
        [so_far, value, key, source]
    } else {
        call(vm, window, *running, write_argc, params, ret_dst)?;
        [value, key, source, Value::UNDEFINED]
    };
    if let Some((receiver, rest)) = vm.regs.get_mut(base..).and_then(|r| r.split_first_mut()) {
        *receiver = this;
        for (slot, item) in rest.iter_mut().zip(args).take(write_argc) {
            *slot = item;
        }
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
    ret_dst: u16,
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
        ret_dst,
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
    if source.as_object().is_none() {
        return Ok(None);
    }
    loop {
        let registers = state(vm, window);
        let packed = registers[METHOD].to_bits();
        let position = next_pos_of(packed);
        if position >= end_of(packed) {
            return Ok(None);
        }
        registers[METHOD] = Value::from_bits(packed + 1);
        let elem = extra::go_on_elem(vm, window, source, packed, position);
        let (found, work) = match elem {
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
            let key = Value::from_i32(position as i32);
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

/// The result after the last element, when none has ended the built-in before. Only `reduce` can
/// fail here, if it got no first value and found no element either.
fn finish(vm: &mut Vm, window: usize, method: Method) -> Result<Value, JsError> {
    let regs = state(vm, window);
    let end = end_of(regs[METHOD].to_bits());
    let result = regs[RESULT];
    Ok(match method {
        Method::MAP | Method::FILTER | Method::ARRAY_FROM => {
            pack(vm, result, method, end);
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
    let resume_pc = vm.frames.last().map_or(0, |caller| caller.pc());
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
