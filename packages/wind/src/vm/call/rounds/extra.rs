// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::array_with_len;
use crate::builtins::collections::keyed;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::{MAX_DENSE_ARRAY_LEN, R};
use crate::compiler::bytecode::{Entry, WIDE_SLOT_BASE};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_INLINE_ELEMENTS, Heap, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call::callback::{constant_receiver, missing_code};
use crate::vm::call::start::{self, Place, find_plain};
use crate::vm::call::trap::answers_itself;
use crate::vm::frame::MAX_CALL_DEPTH;
use crate::vm::packed::Packed;
use crate::vm::{
    CallOutcome, ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, ReturnOutcome, Vm, plain_object,
};

use super::super::fail_call;
use super::{
    CALLBACK, ELEMENT, FLAG_PROXY, FRAME_IS_ROUND, METHOD, NO_RESULT, PHASE_CALLBACK, PHASE_GET,
    PHASE_HAS, PHASE_MASK, PHASE_SHIFT, POSITION, POS_MASK, RESULT, SOURCE, STATE, THIS, Method,
    charge_round, charge_work, complete, count_round, end_of, finish, finish_step_test, is_truthy,
    judge_fast, next, next_pos_of, pack_state, state, throw, write_argc_of, write_args,
    write_reduce_args,
};

const ARRAY_FROM_EPOCH_MASK: u64 = (1u64 << 47) - 1;

pub(super) enum EntryStart {
    Empty,
    Fallback,
    Run(Value, Value, Value, Value),
}

#[inline(never)]
pub(super) fn start_entries(
    vm: &mut Vm,
    method: Method,
    object: ObjectId,
    write_argc: usize,
    slow_only: bool,
) -> EntryStart {
    let entries = method == Method::FOR_EACH_ENTRY;
    let kind = if entries {
        ObjectKind::Map
    } else {
        ObjectKind::Set
    };
    let (found_kind, payload) = vm.heap.kind_payload_of(object);
    if found_kind != kind {
        return EntryStart::Fallback;
    }
    if payload == 0 {
        return EntryStart::Empty;
    }
    let empty = if entries {
        match vm.heap.maps.slot_mut(payload) {
            Some(t) if !t.is_empty() => {
                t.mark_iterated();
                false
            }
            _ => true,
        }
    } else {
        match vm.heap.sets.slot_mut(payload) {
            Some(t) if !t.is_empty() => {
                t.mark_iterated();
                false
            }
            _ => true,
        }
    };
    if empty {
        return EntryStart::Empty;
    }
    EntryStart::Run(
        pack_state(method, 0, write_argc, slow_only),
        Value::from_bits(0),
        Value::UNDEFINED,
        Value::from_bits(u64::from(payload)),
    )
}

/// Reports whether a proxy round step pushed a trap or callback frame or finished.
/// Lets callers map the result to a call outcome or a resumed interpreter loop.
enum ProxyAdvance {
    Pushed,
    Done(Value),
}

/// Reports what the `has` probe decided for the current proxy round element.
/// Keeps the trap push, get transition and hole skip separate from the loop state.
enum HasStep {
    Skip,
    EnterGet,
    Pushed,
}

/// Replaces the packed element position and phase while preserving every other round bit.
/// Keeps packed values finite so GC never treats them as pointers.
#[inline(always)]
fn set_pos_phase(packed: u64, pos: u32, phase: u64) -> u64 {
    (packed & !(u64::from(POS_MASK) | PHASE_MASK)) | u64::from(pos) | (phase << PHASE_SHIFT)
}

/// Maps a round method to the callback builtin magic used by the prepared fallback loop.
/// Returns none for methods that never take the proxy array round path.
fn magic_for(method: Method) -> Option<u16> {
    use crate::builtins::array::extra::{
        BUILD_FILTER, BUILD_MAP, REDUCE_FORWARD, SEARCH_EVERY, SEARCH_FIND, SEARCH_FIND_INDEX,
        SEARCH_FOR_EACH, SEARCH_SOME,
    };
    Some(match method {
        Method::FOR_EACH => SEARCH_FOR_EACH,
        Method::MAP => BUILD_MAP,
        Method::FILTER => BUILD_FILTER,
        Method::FIND => SEARCH_FIND,
        Method::FIND_INDEX => SEARCH_FIND_INDEX,
        Method::SOME => SEARCH_SOME,
        Method::EVERY => SEARCH_EVERY,
        Method::REDUCE => REDUCE_FORWARD,
        _ => return None,
    })
}

/// Starts a proxy-wrapped array callback method in the round state machine after checking
/// that the proxy target is a live array and the method has an in-loop implementation.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn start_proxy_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Method,
    window: usize,
    object: ObjectId,
    source: Value,
    callback: Value,
    this: Value,
    extra: Option<Value>,
    write_argc: usize,
    params: usize,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    let (kind, payload) = vm.heap.kind_payload_of(object);
    if kind != ObjectKind::Proxy {
        return Value::EMPTY.to_bits();
    }
    let Some(data) = vm.heap.proxies.get_raw(payload).copied() else {
        return Value::EMPTY.to_bits();
    };
    if data.revoked
        || !answers_itself(vm, data.target)
        || !data
            .target
            .as_object()
            .is_some_and(|target| vm.heap.header(target).kind == ObjectKind::Array)
    {
        return Value::EMPTY.to_bits();
    }
    let Some(magic) = magic_for(method) else {
        return Value::EMPTY.to_bits();
    };
    let outcome = crate::builtins::with_roots(vm, |vm| {
        vm.root_temp(source);
        vm.root_temp(callback);
        vm.root_temp(this);
        if let Some(init) = extra {
            vm.root_temp(init);
        }
        start_proxy_rooted(
            vm, host, method, magic, window, source, callback, this, extra, write_argc, params,
            resume_pc,
        )
    });
    match outcome {
        Ok(bits) => bits,
        Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
    }
}

/// Runs proxy round setup with inputs rooted and the caller pc synced for trap stack traces.
/// Splits the fallible trap-visible setup from the outer fail-call conversion.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn start_proxy_rooted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: Method,
    magic: u16,
    window: usize,
    source: Value,
    callback: Value,
    this: Value,
    extra: Option<Value>,
    write_argc: usize,
    params: usize,
    resume_pc: u32,
) -> R<u64> {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    let len = crate::builtins::array::length_of(vm, host, source)?;
    if len > u64::from(MAX_DENSE_ARRAY_LEN) {
        let value = crate::builtins::array::extra::run_callback_prepared(
            vm, host, magic, source, len, callback, this, extra, None,
        )?;
        return Ok(value.to_bits());
    }
    let mut result = Value::UNDEFINED;
    match method {
        Method::MAP | Method::FILTER => {
            let species_len = if method == Method::MAP { len } else { 0 };
            let custom = crate::builtins::array::species_create(vm, host, source, species_len)?;
            match custom {
                Some(custom) => {
                    let value = crate::builtins::array::extra::run_callback_prepared(
                        vm,
                        host,
                        magic,
                        source,
                        len,
                        callback,
                        this,
                        extra,
                        Some(Some(custom)),
                    )?;
                    return Ok(value.to_bits());
                }
                None => {
                    if len == 0 {
                        let value = array_with_len(vm, 0)?;
                        return Ok(value.to_bits());
                    }
                    result =
                        array_with_len(vm, if method == Method::MAP { len as u32 } else { 0 })?;
                }
            }
        }
        _ => {
            if len == 0 {
                return match method {
                    Method::FOR_EACH | Method::FIND => Ok(Value::UNDEFINED.to_bits()),
                    Method::FIND_INDEX => Ok(Value::from_i32(-1).to_bits()),
                    Method::SOME => Ok(Value::FALSE.to_bits()),
                    Method::EVERY => Ok(Value::TRUE.to_bits()),
                    Method::REDUCE => match extra {
                        Some(init) => Ok(init.to_bits()),
                        None => Err(JsError::new(
                            ErrorKind::TypeError,
                            "Reduce of empty array with no initial value",
                        )),
                    },
                    _ => Ok(Value::UNDEFINED.to_bits()),
                };
            }
            if method == Method::REDUCE {
                result = extra.unwrap_or(Value::EMPTY);
            }
        }
    }
    let packed = pack_state(method, len as u32, write_argc, true).to_bits() | FLAG_PROXY;
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    *state(vm, window) = [
        Value::from_bits(packed),
        source,
        callback,
        this,
        Value::UNDEFINED,
        Value::from_i32(params.min(usize::from(u16::MAX)) as i32),
        result,
        Value::UNDEFINED,
    ];
    match advance_proxy_index(vm, host, window)? {
        ProxyAdvance::Pushed => Ok(Packed::from_call(CallOutcome::Pushed).to_bits()),
        ProxyAdvance::Done(value) => {
            complete(vm, window, value);
            Ok(Packed::from_call(CallOutcome::Value(value)).to_bits())
        }
    }
}

/// Resumes a proxy array round after a trap or callback returns, validating invariants
/// and advancing to the next element without leaving the interpreter loop.
pub(super) fn proxy_go_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    value: Value,
    frame_on_stack: bool,
) -> ReturnOutcome {
    if frame_on_stack {
        vm.frames.pop();
    }
    match proxy_go_on_inner(vm, host, window, value) {
        Ok(ProxyAdvance::Pushed) => match count_round(vm, host) {
            ReturnOutcome::Rewound => ReturnOutcome::Resumed,
            other => other,
        },
        Ok(ProxyAdvance::Done(done)) => {
            complete(vm, window, done);
            ReturnOutcome::Resumed
        }
        Err(error) => throw(vm, error),
    }
}

/// Processes the value returned by a proxy trap or callback according to the current phase.
/// Leaves errors to the caller so they can unwind at the builtin call site.
fn proxy_go_on_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    value: Value,
) -> Result<ProxyAdvance, JsError> {
    let packed = state(vm, window)[METHOD].to_bits();
    let phase = (packed & PHASE_MASK) >> PHASE_SHIFT;
    let method = method_of_round(packed);
    if phase == PHASE_HAS {
        let present = is_truthy(vm, value);
        let pos = next_pos_of(packed);
        let target = state(vm, window)[ELEMENT];
        if !present {
            let atom = vm.atoms.intern_u64(u64::from(pos));
            if !plain_object::target_allows_any_has_delete(vm, target, atom) {
                crate::builtins::with_roots(vm, |vm| {
                    vm.root_temp(target);
                    crate::builtins::proxy::checks::has(vm, host, target, atom, false)
                })?;
            }
            state(vm, window)[METHOD] =
                Value::from_bits(set_pos_phase(packed, pos + 1, PHASE_CALLBACK));
            return advance_proxy_index(vm, host, window);
        }
        let key_value = state(vm, window)[POSITION];
        return proxy_enter_get(vm, host, window, pos, key_value);
    }
    if phase == PHASE_GET {
        let pos = next_pos_of(packed);
        let target = state(vm, window)[ELEMENT];
        state(vm, window)[ELEMENT] = value;
        if !plain_object::target_allows_any_get_set(vm, target) {
            let atom = vm.atoms.intern_u64(u64::from(pos));
            crate::builtins::with_roots(vm, |vm| {
                vm.root_temp(target);
                vm.root_temp(value);
                crate::builtins::proxy::checks::get(vm, host, target, atom, value)
            })?;
        }
        return proxy_after_get(vm, host, window, pos, value);
    }
    let pos = (next_pos_of(packed) as i32) - 1;
    let result = state(vm, window)[RESULT];
    let element = state(vm, window)[ELEMENT];
    if method == Method::REDUCE {
        state(vm, window)[RESULT] = value;
    }
    if let Some(done) = judge_fast(vm, method, pos, value, result, element) {
        return Ok(ProxyAdvance::Done(done));
    }
    advance_proxy_index(vm, host, window)
}

/// Returns the string key for an element index so proxy traps receive a rooted string value.
/// Keeps key creation before proxy reads so GC safety does not depend on argument order.
fn key_value_of(vm: &mut Vm, pos: u32) -> Value {
    let text = vm.heap.strings.primitive_text(Value::from_i32(pos as i32));
    let text = match text {
        Some(text) => text,
        None => {
            let mut buf = [0u8; 20];
            let digits = crate::atom::format_u64(u64::from(pos), &mut buf);
            vm.heap.strings.intern_str(digits)
        }
    };
    Value::from_string(text)
}

/// Checks target presence for a proxy without a `has` trap using dense storage first.
/// Falls back to the prototype cache or the general proxy path for exotic targets.
fn proxy_has_plain_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source_id: ObjectId,
    target_id: ObjectId,
    pos: u32,
) -> Result<bool, JsError> {
    let header = vm.heap.header(target_id);
    if header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && super::dense_element(&vm.heap, target_id, pos).is_some_and(|value| !value.is_empty())
    {
        return Ok(true);
    }
    let atom = vm.atoms.intern_u64(u64::from(pos));
    match plain_object::has_cached(vm, target_id, atom) {
        Some(found) => Ok(found),
        None => crate::builtins::proxy::proxy_has(vm, host, source_id, atom),
    }
}

/// Runs the `has` phase for one element, pushing a plain `has` trap frame when possible.
/// Falls back to the general proxy path for revoked, nested or non-plain handlers.
fn proxy_has_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    source_id: ObjectId,
    packed: u64,
    pos: u32,
    key_value: Value,
) -> Result<HasStep, JsError> {
    let (kind, payload) = vm.heap.kind_payload_of(source_id);
    let copied = if kind == ObjectKind::Proxy {
        vm.heap.proxies.get_raw(payload).copied()
    } else {
        None
    };
    let data = copied.filter(|data| !data.revoked && answers_itself(vm, data.target));
    if let Some(data) = data {
        match plain_object::read_has_trap(vm, payload, data) {
            Some(Some(has_trap)) => {
                if let Some(trap_id) = has_trap.as_object()
                    && let Some(target_fn) = find_plain(vm, trap_id)
                {
                    charge_work(vm, ELEMENT_ACCESS_WORK)?;
                    state(vm, window)[METHOD] =
                        Value::from_bits(set_pos_phase(packed, pos, PHASE_HAS));
                    state(vm, window)[ELEMENT] = data.target;
                    let base = window + STATE;
                    let place = Place {
                        ret_dst: NO_RESULT,
                        flags: FRAME_IS_ROUND,
                        ..Place::new(base, 2)
                    };
                    start::push(vm, &target_fn, place);
                    start::pass(vm, base, data.handler, &[data.target, key_value]);
                    return Ok(HasStep::Pushed);
                }
            }
            Some(None) => {
                if let Some(target_id) = data.target.as_object() {
                    charge_work(vm, ELEMENT_ACCESS_WORK)?;
                    let present = proxy_has_plain_target(vm, host, source_id, target_id, pos)?;
                    return Ok(if present {
                        HasStep::EnterGet
                    } else {
                        HasStep::Skip
                    });
                }
            }
            _ => {}
        }
    }
    charge_work(vm, ELEMENT_ACCESS_WORK)?;
    let atom = vm.atoms.intern_u64(u64::from(pos));
    let present = crate::builtins::proxy::proxy_has(vm, host, source_id, atom)?;
    Ok(if present {
        HasStep::EnterGet
    } else {
        HasStep::Skip
    })
}

/// Finds the next present proxy element and either enters its get phase or finishes the round.
/// Re-reads the live handler every step so trap swaps and revocations take effect at once.
fn advance_proxy_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
) -> Result<ProxyAdvance, JsError> {
    loop {
        let packed = state(vm, window)[METHOD].to_bits();
        let pos = next_pos_of(packed);
        let method = method_of_round(packed);
        if pos >= end_of(packed) {
            return finish(vm, window, method).map(ProxyAdvance::Done);
        }
        let key_value = key_value_of(vm, pos);
        state(vm, window)[POSITION] = key_value;
        let source = state(vm, window)[SOURCE];
        if method.reads_holes() {
            return proxy_enter_get(vm, host, window, pos, key_value);
        }
        let Some(source_id) = source.as_object() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "proxy source is not an object",
            ));
        };
        match proxy_has_step(vm, host, window, source_id, packed, pos, key_value)? {
            HasStep::Skip => {
                state(vm, window)[METHOD] =
                    Value::from_bits(set_pos_phase(packed, pos + 1, PHASE_CALLBACK));
            }
            HasStep::EnterGet => return proxy_enter_get(vm, host, window, pos, key_value),
            HasStep::Pushed => return Ok(ProxyAdvance::Pushed),
        }
    }
}

/// Reads a proxy target element directly when the handler has no `get` trap.
/// Falls back to the general proxy path when the target needs an accessor lookup.
fn proxy_get_plain_target(vm: &mut Vm, target_id: ObjectId, pos: u32) -> Option<Value> {
    let header = vm.heap.header(target_id);
    if header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && let Some(value) = super::dense_element(&vm.heap, target_id, pos)
    {
        return Some(value);
    }
    let atom = vm.atoms.intern_u64(u64::from(pos));
    plain_object::read_cached(vm, target_id, atom)
}

/// Runs the `get` phase for one element, pushing a plain `get` trap frame when possible.
/// Falls back to the general proxy path for revoked, nested or non-plain handlers.
fn proxy_enter_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    pos: u32,
    key_value: Value,
) -> Result<ProxyAdvance, JsError> {
    let packed = state(vm, window)[METHOD].to_bits();
    let source = state(vm, window)[SOURCE];
    let source_id = source
        .as_object()
        .ok_or_else(|| JsError::new(ErrorKind::TypeError, "proxy source is not an object"))?;
    let (kind, payload) = vm.heap.kind_payload_of(source_id);
    let copied = if kind == ObjectKind::Proxy {
        vm.heap.proxies.get_raw(payload).copied()
    } else {
        None
    };
    let data = copied.filter(|data| !data.revoked && answers_itself(vm, data.target));
    if let Some(data) = data {
        match plain_object::read_get_trap(vm, payload, data) {
            Some(Some(get_trap)) => {
                if let Some(trap_id) = get_trap.as_object()
                    && let Some(target_fn) = find_plain(vm, trap_id)
                {
                    charge_work(vm, ELEMENT_ACCESS_WORK)?;
                    state(vm, window)[METHOD] =
                        Value::from_bits(set_pos_phase(packed, pos, PHASE_GET));
                    state(vm, window)[ELEMENT] = data.target;
                    let base = window + STATE;
                    let place = Place {
                        ret_dst: NO_RESULT,
                        flags: FRAME_IS_ROUND,
                        ..Place::new(base, 3)
                    };
                    start::push(vm, &target_fn, place);
                    start::pass(vm, base, data.handler, &[data.target, key_value, source]);
                    return Ok(ProxyAdvance::Pushed);
                }
            }
            Some(None) => {
                if let Some(target_id) = data.target.as_object()
                    && let Some(value) = proxy_get_plain_target(vm, target_id, pos)
                {
                    charge_work(vm, ELEMENT_ACCESS_WORK)?;
                    return proxy_after_get(vm, host, window, pos, value);
                }
            }
            _ => {}
        }
    }
    charge_work(vm, ELEMENT_ACCESS_WORK)?;
    let atom = vm.atoms.intern_u64(u64::from(pos));
    let value = crate::builtins::proxy::proxy_get(vm, host, source_id, atom, source)?;
    proxy_after_get(vm, host, window, pos, value)
}

/// Consumes an element value, initializing reduce or pushing the mapped callback frame.
/// Roots the element before callback lookup so GC may run while resolving the target.
fn proxy_after_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    pos: u32,
    elem: Value,
) -> Result<ProxyAdvance, JsError> {
    let packed = state(vm, window)[METHOD].to_bits();
    let method = method_of_round(packed);
    if method == Method::REDUCE && state(vm, window)[RESULT].is_empty() {
        state(vm, window)[RESULT] = elem;
        state(vm, window)[METHOD] =
            Value::from_bits(set_pos_phase(packed, pos + 1, PHASE_CALLBACK));
        return advance_proxy_index(vm, host, window);
    }
    state(vm, window)[ELEMENT] = elem;
    charge_work(vm, NATIVE_WORK_PER_STEP)?;
    let callback = state(vm, window)[CALLBACK];
    let Some(callback_id) = callback.as_object() else {
        return Err(missing_code(vm, callback));
    };
    let Some(cb_target) = find_plain(vm, callback_id) else {
        return Err(missing_code(vm, callback));
    };
    let elem = state(vm, window)[ELEMENT];
    let source = state(vm, window)[SOURCE];
    let this = state(vm, window)[THIS];
    let acc = state(vm, window)[RESULT];
    let packed = state(vm, window)[METHOD].to_bits();
    let write_argc = write_argc_of(packed);
    state(vm, window)[METHOD] = Value::from_bits(set_pos_phase(packed, pos + 1, PHASE_CALLBACK));
    let base = window + STATE;
    let place = Place {
        ret_dst: NO_RESULT,
        flags: FRAME_IS_ROUND,
        ..Place::new(base, write_argc)
    };
    start::push(vm, &cb_target, place);
    if let Some(slot) = vm.regs.get_mut(base) {
        *slot = this;
    }
    let args = vm.regs.get_mut(base..).unwrap_or_default();
    if method == Method::REDUCE {
        write_reduce_args(args, write_argc, acc, elem, pos, source);
    } else {
        write_args(args, write_argc, elem, Value::from_i32(pos as i32), source);
    }
    Ok(ProxyAdvance::Pushed)
}

#[inline(always)]
pub(super) fn go_on_elem(
    vm: &mut Vm,
    window: usize,
    source: Value,
    packed: u64,
    index: u32,
) -> Option<Value> {
    if packed & super::FLAG_ARRAY_FROM != 0 {
        let registers = state(vm, window);
        let shape = registers[ELEMENT].to_bits() as u32;
        let pos = registers[POSITION].to_bits();
        array_like_undef(&vm.heap, source, shape, pos, vm.intrinsics.object_proto)
    } else {
        source
            .as_object()
            .and_then(|id| super::dense_element(&vm.heap, id, index))
    }
}

pub(super) fn next_entry(
    vm: &mut Vm,
    window: usize,
    method: Method,
    source: Value,
) -> Option<(Value, Value)> {
    let payload = vm.heap.kind_payload_of(source.as_object()?).1;
    let mut cursor = state(vm, window)[POSITION].to_bits();
    let (key, value) = if method == Method::FOR_EACH_ENTRY {
        keyed::next_entry::<(Value, Value)>(vm, payload, &mut cursor)?
    } else {
        let member = keyed::next_entry::<Value>(vm, payload, &mut cursor)?;
        (member, member)
    };
    state(vm, window)[POSITION] = Value::from_bits(cursor);
    Some((value, key))
}

#[inline(always)]
pub(super) fn method_of_round(packed: u64) -> Method {
    let idx = ((packed >> super::METHOD_SHIFT) & 0xF) as u32;
    if idx == 11 {
        Method::ARRAY_FROM
    } else {
        Method(Method::FOR_EACH.0 + idx)
    }
}

#[inline(always)]
fn append_slice_to_result(heap: &mut Heap, result: Value, items: &[Value]) {
    if let Some(id) = result.as_object() {
        let Some(dst_id) = heap.elements_of(id) else {
            if !items.is_empty() && items.len() <= 8 && items.iter().all(|v| v.is_i32()) {
                let mut ints = [0i32; 8];
                for (slot, &v) in ints.iter_mut().zip(items) {
                    *slot = v.as_i32_unchecked();
                }
                heap.attach_i32_elements(id, &ints[..items.len()]);
                return;
            }
            for &item in items {
                super::append_heap(heap, result, item);
            }
            return;
        };
        if let Some(mut kind) = heap.elements.get_mut(dst_id) {
            match &mut *kind {
                ElementsKind::PackedI32(data)
                    if data.len() + items.len() <= MAX_DENSE_ARRAY_LEN as usize
                        && items.iter().all(|v| v.is_i32()) =>
                {
                    data.extend(items.iter().map(|v| v.as_i32_unchecked()));
                    return;
                }
                ElementsKind::PackedValues(data)
                    if data.len() + items.len() <= MAX_DENSE_ARRAY_LEN as usize =>
                {
                    data.extend_from_slice(items);
                    return;
                }
                _ => {}
            }
        }
    }
    for &item in items {
        super::append_heap(heap, result, item);
    }
}

fn append_arena_to_result(
    heap: &mut Heap,
    res_id: ObjectId,
    src: crate::value::ElementsId,
    src_len: usize,
) -> bool {
    let src_is_i32 = matches!(heap.elements.get(src), Some(ElementsKind::PackedI32(_)));
    let dst_id = match heap.elements_of(res_id) {
        Some(dst_id) => dst_id,
        None => {
            let kind = if src_is_i32 {
                ElementsKind::PackedI32(Vec::with_capacity(src_len))
            } else {
                ElementsKind::PackedValues(Vec::with_capacity(src_len))
            };
            let elements = heap.alloc_elements(kind);
            let mut h = heap.header(res_id);
            h.elements = Some(elements);
            heap.set_header(res_id, &h);
            elements
        }
    };
    if src_is_i32 && matches!(heap.elements.get(dst_id), Some(ElementsKind::PackedI32(_))) {
        let mut taken = match heap.elements.get_mut(dst_id) {
            Some(mut dst_kind) => match &mut *dst_kind {
                ElementsKind::PackedI32(data) => core::mem::take(data),
                _ => return false,
            },
            None => return false,
        };
        if let Some(ElementsKind::PackedI32(d)) = heap.elements.get(src) {
            taken.extend_from_slice(d);
        }
        if let Some(mut dst_kind) = heap.elements.get_mut(dst_id) {
            *dst_kind = ElementsKind::PackedI32(taken);
        }
        return true;
    }
    let mut taken = {
        let Some(mut dst_kind) = heap.elements.get_mut(dst_id) else {
            return false;
        };
        match &mut *dst_kind {
            ElementsKind::PackedValues(data) => core::mem::take(data),
            ElementsKind::Empty => Vec::with_capacity(src_len),
            ElementsKind::InlineValue(v) => {
                let mut vec = Vec::with_capacity(1 + src_len);
                vec.push(*v);
                *dst_kind = ElementsKind::PackedValues(Vec::new());
                vec
            }
            ElementsKind::InlineI32 { len, data } => {
                let slice = ElementsKind::inline_i32_slice(*len, data);
                let mut vec = Vec::with_capacity(slice.len() + src_len);
                vec.extend(slice.iter().map(|&n| Value::from_i32(n)));
                *dst_kind = ElementsKind::PackedValues(Vec::new());
                vec
            }
            ElementsKind::PackedI32(d) => {
                let mut vec = Vec::with_capacity(d.len() + src_len);
                vec.extend(d.iter().map(|&n| Value::from_i32(n)));
                *dst_kind = ElementsKind::PackedValues(Vec::new());
                vec
            }
            _ => return false,
        }
    };
    if let Some(src_kind) = heap.elements.get(src) {
        match src_kind {
            ElementsKind::PackedI32(d) => {
                taken.extend(d.iter().map(|&n| Value::from_i32(n)));
            }
            ElementsKind::PackedF64(d) => {
                taken.extend(d.iter().map(|&f| Value::from_f64(f)));
            }
            ElementsKind::PackedValues(d) => {
                for &v in d {
                    if !v.is_empty() {
                        taken.push(v);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(mut dst_kind) = heap.elements.get_mut(dst_id) {
        *dst_kind = ElementsKind::PackedValues(taken);
    }
    true
}

/// Flattens one callback return value into the `flatMap` result array at depth 1.
/// Handles primitives, non-arrays, and dense arrays directly, bailing on proxies or holes.
pub(super) fn append_flat_mapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    mapped: Value,
) -> Result<(), JsError> {
    let Some(id) = mapped.as_object() else {
        super::append_heap(&mut vm.heap, result, mapped);
        return Ok(());
    };
    let header = vm.heap.header(id);
    if matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) {
        return append_flat_mapped_slow(vm, host, result, mapped);
    }
    if header.kind != ObjectKind::Array {
        super::append_heap(&mut vm.heap, result, mapped);
        return Ok(());
    }
    if header.shape != ShapeId::DENSE_ARRAY {
        return append_flat_mapped_slow(vm, host, result, mapped);
    }
    if header.flags & FLAG_INLINE_ELEMENTS != 0 {
        let len = header.aux_u32;
        let mut buf = [Value::EMPTY; 4];
        let mut out_len = 0usize;
        let mut has_hole = false;
        for i in 0..len {
            let v = vm.heap.inline_value(id, i as u8);
            if v.is_empty() {
                has_hole = true;
            } else {
                buf[out_len] = v;
                out_len += 1;
            }
        }
        if has_hole && !crate::vm::inherits_no_index(vm, header.proto) {
            return append_flat_mapped_slow(vm, host, result, mapped);
        }
        charge_work(vm, u64::from(len) * 2 * ELEMENT_ACCESS_WORK)?;
        append_slice_to_result(&mut vm.heap, result, &buf[..out_len]);
        return Ok(());
    }
    let Some(src) = header.elements else {
        return Ok(());
    };
    let (src_len, need_slow) = match vm.heap.elements.get(src) {
        Some(ElementsKind::Empty) => return Ok(()),
        Some(ElementsKind::Sparse(_)) | None => {
            return append_flat_mapped_slow(vm, host, result, mapped);
        }
        Some(ElementsKind::InlineValue(v)) => {
            let v = *v;
            if v.is_empty() {
                if !crate::vm::inherits_no_index(vm, header.proto) {
                    return append_flat_mapped_slow(vm, host, result, mapped);
                }
                charge_work(vm, 2 * ELEMENT_ACCESS_WORK)?;
                return Ok(());
            }
            charge_work(vm, 2 * ELEMENT_ACCESS_WORK)?;
            super::append_heap(&mut vm.heap, result, v);
            return Ok(());
        }
        Some(ElementsKind::InlineI32 { len, data }) => {
            let n = usize::from(*len);
            let mut buf = [Value::EMPTY; 3];
            for (slot, &x) in buf
                .iter_mut()
                .zip(ElementsKind::inline_i32_slice(*len, data))
            {
                *slot = Value::from_i32(x);
            }
            charge_work(vm, (n as u64) * 2 * ELEMENT_ACCESS_WORK)?;
            append_slice_to_result(&mut vm.heap, result, &buf[..n]);
            return Ok(());
        }
        Some(ElementsKind::PackedI32(d)) => (d.len(), false),
        Some(ElementsKind::PackedF64(d)) => (d.len(), false),
        Some(ElementsKind::PackedValues(d)) => {
            let has_hole = d.iter().any(|v| v.is_empty());
            (
                d.len(),
                has_hole && !crate::vm::inherits_no_index(vm, header.proto),
            )
        }
    };
    if need_slow {
        return append_flat_mapped_slow(vm, host, result, mapped);
    }
    let Some(res_id) = result.as_object() else {
        return append_flat_mapped_slow(vm, host, result, mapped);
    };
    let dst_len = vm
        .heap
        .elements_of(res_id)
        .and_then(|e| vm.heap.elements.get(e))
        .map_or(0, |k| k.len() as usize);
    if dst_len + src_len > MAX_DENSE_ARRAY_LEN as usize {
        return append_flat_mapped_slow(vm, host, result, mapped);
    }
    charge_work(vm, (src_len as u64) * 2 * ELEMENT_ACCESS_WORK)?;
    if !append_arena_to_result(&mut vm.heap, res_id, src, src_len) {
        return append_flat_mapped_slow(vm, host, result, mapped);
    }
    Ok(())
}

/// Appends one element to a `flatMap` result array, growing past `MAX_DENSE_ARRAY_LEN`.
/// Avoids `push_element`'s dense cap so large `flatMap` outputs match `RootedList`.
fn push_flat_result(vm: &mut Vm, result: Value, value: Value) -> Result<(), JsError> {
    let Some(id) = result.as_object() else {
        return Ok(());
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        let elements = vm
            .heap
            .alloc_elements(ElementsKind::PackedValues(alloc::vec![value]));
        let mut h = vm.heap.header(id);
        h.elements = Some(elements);
        vm.heap.set_header(id, &h);
        return Ok(());
    };
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
        return Ok(());
    };
    if !matches!(&*kind, ElementsKind::PackedValues(_)) {
        kind.promote_to_values();
    }
    if let ElementsKind::PackedValues(data) = &mut *kind {
        if data.len() >= u32::MAX as usize {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid array length"));
        }
        data.try_reserve(1)
            .map_err(|_| JsError::new(ErrorKind::RangeError, "Array allocation failed"))?;
        data.push(value);
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn append_flat_mapped_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    mapped: Value,
) -> Result<(), JsError> {
    let base = vm.enter_roots();
    vm.root_temp(mapped);
    let outcome = (|| -> Result<(), JsError> {
        if crate::builtins::array::is_array_value(vm, host, mapped)? {
            let len = crate::builtins::array::length_of(vm, host, mapped)?;
            for index in 0..len {
                let iter_roots = vm.heap.roots.len();
                if let Some(val) = crate::builtins::array::present_at(vm, host, mapped, index)? {
                    push_flat_result(vm, result, val)?;
                }
                vm.heap.roots.truncate(iter_roots);
            }
        } else {
            push_flat_result(vm, result, mapped)?;
        }
        Ok(())
    })();
    vm.exit_roots(base);
    outcome
}

/// Validates a `flatMap` callback result before mutating VM state in `step_special_body`.
/// Returns `(added_len, extra_work)` for hole-free dense arrays and non-proxy values.
#[inline(always)]
fn flat_mapped_fast_info(heap: &Heap, mapped: Value) -> Option<(usize, u64)> {
    let Some(id) = mapped.as_object() else {
        return Some((1, 0));
    };
    let header = heap.header(id);
    if matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) {
        return None;
    }
    if header.kind != ObjectKind::Array {
        return Some((1, 0));
    }
    if header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    if header.flags & FLAG_INLINE_ELEMENTS != 0 {
        let len = header.aux_u32;
        for i in 0..len {
            if heap.inline_value(id, i as u8).is_empty() {
                return None;
            }
        }
        return Some((len as usize, u64::from(len) * 2 * ELEMENT_ACCESS_WORK));
    }
    let Some(src) = header.elements else {
        return Some((0, 0));
    };
    match heap.elements.get(src)? {
        ElementsKind::Empty => Some((0, 0)),
        ElementsKind::PackedI32(d) => Some((d.len(), (d.len() as u64) * 2 * ELEMENT_ACCESS_WORK)),
        ElementsKind::PackedF64(d) => Some((d.len(), (d.len() as u64) * 2 * ELEMENT_ACCESS_WORK)),
        ElementsKind::InlineI32 { len, .. } => {
            Some((usize::from(*len), u64::from(*len) * 2 * ELEMENT_ACCESS_WORK))
        }
        ElementsKind::InlineValue(v) if !v.is_empty() => Some((1, 2 * ELEMENT_ACCESS_WORK)),
        ElementsKind::PackedValues(d) if !d.iter().any(|v| v.is_empty()) => {
            Some((d.len(), (d.len() as u64) * 2 * ELEMENT_ACCESS_WORK))
        }
        _ => None,
    }
}

#[inline(always)]
fn append_flat_fast_infallible(heap: &mut Heap, result: Value, mapped: Value) {
    let Some(id) = mapped.as_object() else {
        super::append_heap(heap, result, mapped);
        return;
    };
    let header = heap.header(id);
    if header.kind != ObjectKind::Array {
        super::append_heap(heap, result, mapped);
        return;
    }
    if header.flags & FLAG_INLINE_ELEMENTS != 0 {
        let mut buf = [Value::EMPTY; 4];
        let items = heap.copy_inline_elements(id, header.aux_u32, &mut buf);
        append_slice_to_result(heap, result, items);
        return;
    }
    let Some(src) = header.elements else {
        return;
    };
    let (inline_n, inline_buf, arena_len) = match heap.elements.get(src) {
        Some(ElementsKind::InlineValue(v)) => {
            super::append_heap(heap, result, *v);
            return;
        }
        Some(ElementsKind::InlineI32 { len, data }) => {
            let n = usize::from(*len);
            let mut buf = [Value::EMPTY; 3];
            for (slot, &x) in buf
                .iter_mut()
                .zip(ElementsKind::inline_i32_slice(*len, data))
            {
                *slot = Value::from_i32(x);
            }
            (n, buf, 0)
        }
        Some(ElementsKind::PackedI32(d)) => (0, [Value::EMPTY; 3], d.len()),
        Some(ElementsKind::PackedF64(d)) => (0, [Value::EMPTY; 3], d.len()),
        Some(ElementsKind::PackedValues(d)) => (0, [Value::EMPTY; 3], d.len()),
        _ => return,
    };
    if inline_n > 0 {
        append_slice_to_result(heap, result, &inline_buf[..inline_n]);
        return;
    }
    if let Some(res_id) = result.as_object() {
        append_arena_to_result(heap, res_id, src, arena_len);
    }
}

#[inline(always)]
fn step_flat_map_fast(
    vm: &mut Vm,
    window: usize,
    packed: u64,
    rounds: u32,
    write_argc: usize,
    value: Value,
) -> bool {
    let next_pos = super::next_pos_of(packed);
    if next_pos >= super::end_of(packed) {
        return false;
    }
    let (source, result) = {
        let st = state(vm, window);
        (st[SOURCE], st[RESULT])
    };
    let Some(elem) = source
        .as_object()
        .and_then(|id| super::dense_element(&vm.heap, id, next_pos))
    else {
        return false;
    };
    let Some((added_len, extra_work)) = flat_mapped_fast_info(&vm.heap, value) else {
        return false;
    };
    let dst_len = result
        .as_object()
        .and_then(|id| vm.heap.elements_of(id))
        .and_then(|e| vm.heap.elements.get(e))
        .map_or(0, |k| k.len() as usize);
    if dst_len + added_len > MAX_DENSE_ARRAY_LEN as usize {
        return false;
    }
    if vm.fuel != u64::MAX {
        let work = NATIVE_WORK_PER_STEP + 2 * ELEMENT_ACCESS_WORK + extra_work;
        let total = vm.work_remainder.wrapping_add(work);
        let steps = total / NATIVE_WORK_PER_STEP;
        if vm.fuel <= steps {
            return false;
        }
        vm.fuel -= steps;
        vm.work_remainder = total % NATIVE_WORK_PER_STEP;
    }
    vm.tier_up.rounds = rounds;
    if let Some(tail) = vm.regs.get_mut(window..)
        && let Some((st, args)) = tail.split_first_chunk_mut::<STATE>()
    {
        st[METHOD] = Value::from_bits(packed + 1);
        write_args(
            args,
            write_argc,
            elem,
            Value::from_i32(next_pos as i32),
            source,
        );
    }
    finish_step_test(vm, window, write_argc);
    if added_len > 0 {
        append_flat_fast_infallible(&mut vm.heap, result, value);
    }
    true
}

#[inline(always)]
pub(in crate::vm::call) fn step_fast(
    vm: &mut Vm,
    reg_base: u32,
    ret_dst: u16,
    value: Value,
) -> bool {
    if ret_dst & 1 != 0 {
        return step_special(vm, reg_base, value);
    }
    super::step_dense(vm, reg_base, value)
}

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_special -> (step_special_slot, step_special_slow, step_special_body)(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

#[inline(always)]
fn step_special_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    if vm.open_upvals_top > reg_base {
        return false;
    }
    let Some(window) = (reg_base as usize).checked_sub(STATE) else {
        return false;
    };
    let Some((rounds, next_fuel)) = super::fast_round_fuel(vm) else {
        return false;
    };
    let Some(tail) = vm.regs.get_mut(window..) else {
        return false;
    };
    let Some((st, args)) = tail.split_first_chunk_mut::<STATE>() else {
        return false;
    };
    let packed = st[METHOD].to_bits();
    if packed & super::FLAG_SLOW_ONLY != 0 {
        return false;
    }
    let write_argc = write_argc_of(packed);
    if args.len() <= write_argc {
        return false;
    }
    if packed & super::FLAG_ENTRIES != 0 {
        let payload = st[ELEMENT].to_bits() as u32;
        let cursor = st[POSITION].to_bits();
        let (val, key, next_cursor) = if packed & super::FLAG_MAP_ENTRY != 0 {
            let Some(table) = vm.heap.maps.get_raw(payload) else {
                return false;
            };
            let Some(((k, v), next_c)) = table.fast_live_at(cursor) else {
                return false;
            };
            (v, k, next_c)
        } else {
            let Some(table) = vm.heap.sets.get_raw(payload) else {
                return false;
            };
            let Some((m, next_c)) = table.fast_live_at(cursor) else {
                return false;
            };
            (m, m, next_c)
        };
        st[POSITION] = Value::from_bits(next_cursor);
        let source = if write_argc >= 3 {
            st[SOURCE]
        } else {
            Value::UNDEFINED
        };
        write_args(args, write_argc, val, key, source);
        super::commit_round(&mut vm.tier_up, &mut vm.fuel, rounds, next_fuel);
        finish_step_test(vm, window, write_argc);
        return true;
    }
    if packed & super::FLAG_ARRAY_FROM == 0 {
        return step_flat_map_fast(vm, window, packed, rounds, write_argc, value);
    }
    let next_pos = super::next_pos_of(packed);
    if next_pos >= super::end_of(packed) {
        return false;
    }
    let source = st[SOURCE];
    let Some(elem) = array_like_undef(
        &vm.heap,
        source,
        st[ELEMENT].to_bits() as u32,
        st[POSITION].to_bits(),
        vm.intrinsics.object_proto,
    ) else {
        return false;
    };
    if !charge_round(&mut vm.fuel, &mut vm.work_remainder, packed) {
        return false;
    }
    vm.tier_up.rounds = rounds;
    st[METHOD] = Value::from_bits(packed + 1);
    let result = st[RESULT];
    write_args(
        args,
        write_argc,
        elem,
        Value::from_i32(next_pos as i32),
        source,
    );
    finish_step_test(vm, window, write_argc);
    let index = next_pos - 1;
    let elements = result.as_object().and_then(|id| vm.heap.elements_of(id));
    if let Some(elements) = elements
        && let Some(mut kind) = vm.heap.elements.get_mut_storing_at(elements, index, value)
        && let ElementsKind::PackedValues(values) = &mut *kind
        && let Some(slot) = values.get_mut(index as usize)
    {
        *slot = value;
    }
    true
}

#[inline(always)]
pub(super) fn array_like_undef(
    heap: &Heap,
    source: Value,
    saved_shape: u32,
    saved_pos: u64,
    object_proto: Option<ObjectId>,
) -> Option<Value> {
    let id = source.as_object()?;
    let header = heap.header(id);
    let expected_proto = if (saved_pos >> 47) != 0 {
        object_proto
    } else {
        None
    };
    (header.shape.0 == saved_shape
        && !crate::heap::Heap::has_elements(&header)
        && header.proto == expected_proto
        && (heap.shapes.global_proto_epoch() & ARRAY_FROM_EPOCH_MASK)
            == (saved_pos & ARRAY_FROM_EPOCH_MASK))
        .then_some(Value::UNDEFINED)
}

/// Handles unmapped `Array.from(items)` inside the shortcut without falling through
/// `call_native_slow` or running `collect_plain` twice on custom JS iterables.
#[inline(always)]
fn collect_array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this_ctor: Value,
    items: Value,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    if crate::builtins::array::from::can_collect_plain(vm, items) {
        let base = vm.enter_roots();
        vm.root_temp(items);
        let collected = crate::vm::collect_plain(vm, host, items);
        vm.exit_roots(base);
        match collected {
            Ok(Some(array)) => return array.to_bits(),
            Ok(None) => {}
            Err(error) => return Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        }
    }
    match crate::builtins::array::from::from_plain_unmapped(vm, host, items, this_ctor) {
        Ok(array) => array.to_bits(),
        Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
    }
}

/// Runs the mapped iterable fallback for a proxy or custom array source without rechecking inputs.
/// Converts setup errors into the same call failure path as the main array shortcut.
#[allow(clippy::too_many_arguments)]
fn mapped_array_from_fallback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    callback: Value,
    this_arg: Value,
    this_ctor: Value,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    match crate::builtins::array::from::from_plain_iterable_mapped(
        vm, host, items, callback, this_arg, this_ctor,
    ) {
        Ok(array) => array.to_bits(),
        Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn start_array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    if argc == 0 {
        return Value::EMPTY.to_bits();
    }
    let this_ctor = vm.regs[window + 1];
    if this_ctor.as_object() != vm.intrinsics.array_ctor {
        return Value::EMPTY.to_bits();
    }
    let items = vm.regs[window + 2];
    if argc == 1 || vm.regs[window + 3].is_undefined() {
        if items.is_nullish() {
            return Value::EMPTY.to_bits();
        }
        return collect_array_from(vm, host, this_ctor, items, instr_pc, resume_pc);
    }
    let Some(frame) = vm.frames.last() else {
        return Value::EMPTY.to_bits();
    };
    let depth = frame.call_depth(MAX_CALL_DEPTH);
    if vm.frames.len() >= depth || usize::from(a) + STATE > usize::from(WIDE_SLOT_BASE) {
        return Value::EMPTY.to_bits();
    }
    let callback = vm.regs[window + 3];
    let this_arg = if argc >= 3 {
        vm.regs[window + 4]
    } else {
        Value::UNDEFINED
    };
    let Some(callback_id) = callback.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let Some(entry) = find_plain(vm, callback_id).map(|target| target.entry) else {
        return Value::EMPTY.to_bits();
    };
    let Some(this) = constant_receiver(vm, entry, this_arg) else {
        return Value::EMPTY.to_bits();
    };
    let Some(items_id) = items.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let header = vm.heap.header(items_id);
    if header.kind == ObjectKind::Set && crate::vm::is_plain_set(vm, items_id) {
        if let Some(caller) = vm.frames.last_mut() {
            caller.set_pc(resume_pc);
        }
        return match crate::builtins::array::from::from_plain_set_mapped(
            vm, host, items, items_id, callback, this_arg,
        ) {
            Ok(array) => array.to_bits(),
            Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        };
    }
    if header.kind != ObjectKind::Ordinary
        || !header.shape.is_dynamic()
        || header.elements.is_some()
        || (header.proto != vm.intrinsics.object_proto && header.proto.is_some())
    {
        return mapped_array_from_fallback(
            vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
        );
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    if let Some(proto) = header.proto
        && (plain_object::has_cached(vm, proto, iter_atom) != Some(false)
            || !crate::vm::inherits_no_index(vm, Some(proto)))
    {
        return mapped_array_from_fallback(
            vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
        );
    }
    let Some(shape) = vm.heap.shapes.shape(header.shape) else {
        return mapped_array_from_fallback(
            vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
        );
    };
    let len_val = if shape.prop_count() == 1 && shape.last_atom() == Atom::LENGTH {
        let slot = shape.last_slot();
        if slot.flags.is_accessor() {
            return mapped_array_from_fallback(
                vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
            );
        }
        vm.heap.inline_value(items_id, slot.offset as u8)
    } else {
        if plain_object::has_cached(vm, items_id, iter_atom) != Some(false) {
            return mapped_array_from_fallback(
                vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
            );
        }
        let Some(Some(value)) = plain_object::read(vm, items_id, Atom::LENGTH) else {
            return mapped_array_from_fallback(
                vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
            );
        };
        value
    };
    let Some(len_i32) = len_val.as_i32() else {
        return mapped_array_from_fallback(
            vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
        );
    };
    if len_i32 < 0 || (len_i32 as u32) > 1_000_000 {
        return mapped_array_from_fallback(
            vm, host, items, callback, this_arg, this_ctor, instr_pc, resume_pc,
        );
    }
    let length = len_i32 as u32;
    if length == 0 {
        return array_with_len(vm, 0)
            .map_or(Value::EMPTY, |value| value)
            .to_bits();
    }
    let saved_shape = header.shape.0;
    let has_proto = u64::from(header.proto.is_some());
    let Ok(result) = array_with_len(vm, length) else {
        return Value::EMPTY.to_bits();
    };
    let saved_pos =
        (vm.heap.shapes.global_proto_epoch() & ARRAY_FROM_EPOCH_MASK) | (has_proto << 47);
    let params = entry.parameters();
    let write_argc = if entry.has(Entry::READS_EXTRA_ARGS) {
        2
    } else {
        params.min(2)
    };
    let packed = pack_state(Method::ARRAY_FROM, length, write_argc, params > 2);
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    *state(vm, window) = [
        packed,
        items,
        callback,
        this,
        Value::from_bits(saved_pos),
        Value::from_i32(params.min(usize::from(u16::MAX)) as i32),
        result,
        Value::from_bits(u64::from(saved_shape)),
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
