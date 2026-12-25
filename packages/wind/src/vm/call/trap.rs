// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the traps of proxies in the current interpreter loop, like accessors. The answer of a trap
//! can contradict its target, so its frame comes with a note of what the return has to check.

use crate::atom::Atom;
use crate::builtins::proxy::checks;
use crate::compiler::bytecode::{ElemIndex, ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::error::JsError;
use crate::heap::{FLAG_FROZEN, FLAG_SEALED, ObjHeader, ObjectKind, ProxyData};
use crate::value::{ObjectId, ShapeId, Value};

use super::super::call_cold::is_private_atom;
use super::super::dispatch::bool_value;
use super::super::frame::{CallFrame, FRAME_IS_STRICT, FRAME_IS_TRAP, NO_RESULT};
use super::super::property::atom_key_value;
use super::super::property_errors::refused_by_proxy;
use super::super::{OpResult, Vm, ops, plain_object};
use super::body_of;
use super::start::{self, Place, find_plain};

/// The target, the name and what `set` assigns. A trap may assign to its parameters, so the
/// caller gets registers of its own for these, right below the frame of the trap.
pub(super) const NOTE: usize = 3;

/// The traps get different numbers of arguments, which the frame knows anyway. That number
/// tells the return which of them has finished.
const HAS_ARGS: u16 = 2;
const GET_ARGS: u16 = 3;

/// Where the running instruction wants its answer, and where its function goes on afterwards.
/// These are a register and a position of the frame on top.
struct Answer {
    dest: u16,
    resume_pc: u32,
}

impl Answer {
    /// Reads that from the instruction, so no caller can get it wrong. An instruction that is not
    /// listed or has more to do with the answer gets `None`, and then Rust calls the trap.
    fn of(vm: &mut Vm, instr_pc: u32) -> Option<Self> {
        let chunk = vm.frames.last()?.chunk();
        let code = &body_of(vm, chunk).ok()?.code;
        let at = instr_pc as usize;
        let word = *code.get(at)?;
        let a = decode_a(word);
        let (dest, words) = match decode_op(word) {
            Opcode::GetPropIc | Opcode::GetElem | Opcode::GetElemRef => (u16::from(a), 1),
            Opcode::SetPropIc | Opcode::SetElem => (NO_RESULT, 1),
            Opcode::Ext if a == ExtOp::In as u8 => (decode_bx(word) & 0xFF, 2),
            Opcode::GetElemAt if !ElemIndex::from_word(*code.get(at + 1)?).value_to_int() => {
                (u16::from(a), 2)
            }
            Opcode::SetElemAt => (NO_RESULT, 2),
            _ => return None,
        };
        Some(Self {
            dest,
            resume_pc: instr_pc + words,
        })
    }
}

/// How a trap entry site gets the destination and resume point for its answer.
/// Property sites pass a direct answer, element sites decode the instruction lazily.
enum TrapAnswer {
    Direct(Answer),
    At(u32),
    None,
}

impl TrapAnswer {
    fn resolve(self, vm: &mut Vm) -> Option<Answer> {
        match self {
            Self::Direct(answer) => Some(answer),
            Self::At(instr_pc) => Answer::of(vm, instr_pc),
            Self::None => None,
        }
    }
}

/// Finds the trap `name` of a proxy for an access to `atom`. The outer `None` means that this
/// or the check afterwards may call something, which only the general path is prepared for.
fn trap_of_payload(
    vm: &mut Vm,
    payload: u32,
    name: Atom,
    atom: Atom,
) -> Option<(ProxyData, Option<Value>)> {
    if is_private_atom(atom) {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read_trap(vm, payload, data, name)?;
    Some((data, trap))
}

/// Whether the own properties of `target` are in the heap. The embedder has those of its objects
/// and of some typed arrays, and another proxy has traps of its own.
#[inline(always)]
pub(super) fn answers_itself(vm: &Vm, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let Some(&[g0, g1]) = vm
        .heap
        .cells
        .get(id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return false;
    };
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    g0[0] as u32 != ShapeId::PROXY.0
        && kind != ObjectKind::Host as u8
        && kind != ObjectKind::Proxy as u8
        && kind != ObjectKind::TypedArray as u8
}

/// Pushes the frame of a trap, above the registers of the note. `None` leaves everything as it was,
/// for functions that do more than to run a frame.
#[inline(always)]
fn push<const N: usize>(
    vm: &mut Vm,
    data: ProxyData,
    trap: Value,
    args: [Value; N],
    note: [Value; NOTE],
    answer: Answer,
) -> Option<OpResult> {
    let callee = trap.as_object()?;
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    if !vm
        .frames
        .last()
        .is_some_and(|caller| depth < caller.call_depth(limit))
    {
        return None;
    }
    let target = find_plain(vm, callee)?;
    let below = vm.register_top();
    let base = below + NOTE;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_reg_end(base as u32);
        caller.set_pc(answer.resume_pc);
    }
    let place = Place {
        ret_dst: answer.dest,
        flags: FRAME_IS_TRAP,
        ..Place::new(base, N)
    };
    start::push(vm, &target, place);
    if let Some(saved) = vm.regs[below..].first_chunk_mut::<NOTE>() {
        *saved = note;
    }
    start::pass(vm, base, data.handler, args);
    Some(OpResult::Caught)
}

pub(super) fn atom_note(atom: Atom) -> Value {
    Value::from_i32(atom.0 as i32)
}

/// Enters a `get` trap from a property IC site whose proxy payload is already known.
/// Avoids re-reading the proxy header and skips `get_prop_ic_with`.
#[inline(never)]
pub(crate) fn enter_get_direct(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    dest: u16,
    resume_pc: u32,
) -> Option<OpResult> {
    if is_private_atom(atom) {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read_get_trap(vm, payload, data)?;
    let Some(trap) = trap else {
        let found = plain_object::read_cached(vm, data.target.as_object()?, atom)?;
        return Some(OpResult::Value(found));
    };
    let key_value = atom_key_value(vm, atom);
    let answer = Answer { dest, resume_pc };
    let args = [data.target, key_value, proxy];
    let note = [data.target, atom_note(atom), Value::UNDEFINED];
    push(vm, data, trap, args, note, answer)
}

/// Reads `proxy[atom]` for a property IC site. `Caught` continues in the trap, while `None`
/// leaves everything untouched for the general path.
#[inline(never)]
pub(crate) fn enter_get(
    vm: &mut Vm,
    proxy: Value,
    atom: Atom,
    dest: Option<u16>,
    resume_pc: u32,
) -> Option<OpResult> {
    let (kind, payload) = vm.heap.kind_payload_of(proxy.as_object()?);
    if kind != ObjectKind::Proxy {
        return None;
    }
    let answer = match dest {
        Some(dest) => TrapAnswer::Direct(Answer { dest, resume_pc }),
        None => TrapAnswer::None,
    };
    start_get(vm, proxy, payload, atom, None, answer)
}

/// Assigns `proxy[atom] = value` for a property IC site. A proxy without a `set` trap
/// returns `None` so the general path assigns to the target.
#[inline(never)]
pub(crate) fn enter_set(
    vm: &mut Vm,
    proxy: Value,
    atom: Atom,
    value: Value,
    resume_pc: u32,
) -> Option<OpResult> {
    let (kind, payload) = vm.heap.kind_payload_of(proxy.as_object()?);
    if kind != ObjectKind::Proxy {
        return None;
    }
    let answer = TrapAnswer::Direct(Answer {
        dest: NO_RESULT,
        resume_pc,
    });
    start_set(vm, proxy, payload, atom, None, value, answer)
}

#[inline(always)]
fn start_get(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    key: Option<Value>,
    answer: TrapAnswer,
) -> Option<OpResult> {
    if is_private_atom(atom) {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read_get_trap(vm, payload, data)?;
    let Some(trap) = trap else {
        let found = plain_object::read_cached(vm, data.target.as_object()?, atom)?;
        return Some(OpResult::Value(found));
    };
    let answer = answer.resolve(vm)?;
    let key_value = key.unwrap_or_else(|| atom_key_value(vm, atom));
    let args = [data.target, key_value, proxy];
    let note = [data.target, atom_note(atom), Value::UNDEFINED];
    push(vm, data, trap, args, note, answer)
}

#[inline(always)]
fn start_set(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    key: Option<Value>,
    value: Value,
    answer: TrapAnswer,
) -> Option<OpResult> {
    let (data, trap) = trap_of_payload(vm, payload, Atom::SET, atom)?;
    let trap = trap?;
    let answer = answer.resolve(vm)?;
    let key_value = key.unwrap_or_else(|| atom_key_value(vm, atom));
    let args = [data.target, key_value, value, proxy];
    let note = [data.target, atom_note(atom), value];
    push(vm, data, trap, args, note, answer)
}

#[inline(never)]
pub(crate) fn enter_has(vm: &mut Vm, proxy: Value, key: Value, instr_pc: u32) -> Option<OpResult> {
    let (payload, atom, key_value) = key_of_proxy(vm, proxy, key)?;
    let (data, trap) = trap_of_payload(vm, payload, Atom::HAS, atom)?;
    let Some(trap) = trap else {
        let found = plain_object::has_cached(vm, data.target.as_object()?, atom)?;
        return Some(OpResult::Value(bool_value(found)));
    };
    let answer = Answer::of(vm, instr_pc)?;
    let args = [data.target, key_value];
    let note = [data.target, atom_note(atom), Value::UNDEFINED];
    push(vm, data, trap, args, note, answer)
}

#[inline(never)]
pub(crate) fn enter_get_element(
    vm: &mut Vm,
    proxy: Value,
    key: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let (payload, atom, key_value) = key_of_proxy(vm, proxy, key)?;
    start_get(
        vm,
        proxy,
        payload,
        atom,
        Some(key_value),
        TrapAnswer::At(instr_pc),
    )
}

#[inline(never)]
pub(crate) fn enter_set_element(
    vm: &mut Vm,
    proxy: Value,
    key: Value,
    value: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let (payload, atom, key_value) = key_of_proxy(vm, proxy, key)?;
    start_set(
        vm,
        proxy,
        payload,
        atom,
        Some(key_value),
        value,
        TrapAnswer::At(instr_pc),
    )
}

/// Returns the proxy payload, property atom, and canonical key value when `object` is a
/// proxy and `key` needs no object coercion.
fn key_of_proxy(vm: &mut Vm, object: Value, key: Value) -> Option<(u32, Atom, Value)> {
    let (kind, payload) = vm.heap.kind_payload_of(object.as_object()?);
    if kind != ObjectKind::Proxy {
        return None;
    }
    if let Some(symbol) = key.as_symbol() {
        return Some((payload, Atom::from_symbol(symbol), key));
    }
    if let Some(text) = key.as_string() {
        return Some((payload, ops::string_to_atom(vm, text), key));
    }
    let text = key
        .as_i32()
        .and_then(|_| vm.heap.strings.primitive_text(key))?;
    Some((
        payload,
        ops::string_to_atom(vm, text),
        Value::from_string(text),
    ))
}

/// Whether a definition on `receiver` forwards directly to `target`, checked through the
/// property caches for absent `getOwnPropertyDescriptor` and `defineProperty` traps.
pub(super) fn defines_on(vm: &mut Vm, receiver: Value, target: ObjectId) -> bool {
    let proxy = receiver.as_object().map(|id| vm.heap.kind_payload_of(id));
    let Some((ObjectKind::Proxy, raw)) = proxy else {
        return false;
    };
    let data = vm.heap.proxies.get_raw(raw).filter(|data| !data.revoked);
    let Some((data, handler)) = data.and_then(|data| Some((*data, data.handler.as_object()?)))
    else {
        return false;
    };
    if data.target.as_object() != Some(target) {
        return false;
    }
    let no_desc = plain_object::read_cached(vm, handler, Atom::GET_OWN_PROPERTY_DESCRIPTOR)
        .is_some_and(Value::is_nullish);
    no_desc
        && plain_object::read_cached(vm, handler, Atom::DEFINE_PROPERTY)
            .is_some_and(Value::is_nullish)
}

/// Handles `Reflect.set` on an extensible unshared dense array, covering element overwrite,
/// hole fill or append when prototypes hold no index, and same-or-shorter `length` writes.
pub(super) fn reflect_set_dense_array(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
    receiver: Value,
    same_target: bool,
) -> Option<Value> {
    let checked = crate::heap::FLAG_EXTENSIBLE
        | crate::heap::FLAG_IS_PROTO
        | FLAG_FROZEN
        | FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS;
    if header.flags & checked != crate::heap::FLAG_EXTENSIBLE {
        return None;
    }
    if !same_target && !defines_on(vm, receiver, id) {
        return None;
    }
    if atom == Atom::LENGTH {
        return set_dense_length(vm, header, value);
    }
    let index = super::super::property_cold::atom_index(vm, atom)?;
    let elements = header.elements?;
    if vm.heap.elements.overwrite(elements, index, value).is_some() {
        return Some(Value::TRUE);
    }
    if index <= vm.heap.elements.len(elements)
        && index < crate::builtins::MAX_DENSE_ARRAY_LEN
        && super::super::inherits_no_index(vm, header.proto)
        && vm.heap.elements.fill_or_append(elements, index, value) == Some(true)
    {
        return Some(Value::TRUE);
    }
    None
}

fn set_dense_length(vm: &mut Vm, header: ObjHeader, value: Value) -> Option<Value> {
    let new_len = value.as_i32().and_then(|n| u32::try_from(n).ok())?;
    if new_len > crate::builtins::MAX_DENSE_ARRAY_LEN {
        return None;
    }
    let Some(elements) = header.elements else {
        return (new_len == 0).then_some(Value::TRUE);
    };
    let cur_len = vm.heap.elements.len(elements);
    if new_len == cur_len {
        return Some(Value::TRUE);
    }
    if new_len > cur_len {
        return None;
    }
    let mut kind = vm.heap.elements.get_mut_to_pop(elements)?;
    match &mut *kind {
        crate::heap::ElementsKind::PackedI32(data) => data.truncate(new_len as usize),
        crate::heap::ElementsKind::PackedF64(data) => data.truncate(new_len as usize),
        crate::heap::ElementsKind::PackedValues(data) => data.truncate(new_len as usize),
        crate::heap::ElementsKind::InlineI32 { len, .. } => *len = new_len as u8,
        crate::heap::ElementsKind::InlineValue(_) if new_len == 0 => {
            *kind = crate::heap::ElementsKind::Empty;
        }
        crate::heap::ElementsKind::InlineValue(_) => {}
        _ => return None,
    }
    Some(Value::TRUE)
}

/// Validates a trap return inside `fast_return` when the target imposes no invariant error.
/// Returns `Value::EMPTY` without dropping the note so `finish_trap` can run the full checks.
#[inline(always)]
pub(super) fn finish_trap_fast(
    vm: &mut Vm,
    caller_strict: bool,
    reg_base: u32,
    argc: u16,
    value: Value,
) -> Value {
    finish_trap_fast_inner(vm, caller_strict, reg_base, argc, value).unwrap_or(Value::EMPTY)
}

#[inline(always)]
fn finish_trap_fast_inner(
    vm: &mut Vm,
    caller_strict: bool,
    reg_base: u32,
    argc: u16,
    value: Value,
) -> Option<Value> {
    let base = reg_base as usize;
    let target = *vm.regs.get(base.checked_sub(NOTE)?)?;
    let answer = match argc {
        GET_ARGS => {
            let id = target.as_object()?;
            let &[g0, g1] = vm.heap.cells.get(id.raw() as usize..)?.first_chunk::<2>()?;
            let shape = ShapeId(g0[0] as u32);
            let elements = g0[1] as u32;
            let word3 = g1[1];
            let flags = word3 as u16;
            let kind = ((word3 >> 16) & 0xFF) as u8;
            let fast_ok = (kind == ObjectKind::Ordinary as u8
                || kind == ObjectKind::Map as u8
                || kind == ObjectKind::Set as u8)
                && elements == 0
                && flags & (FLAG_FROZEN | FLAG_SEALED) == 0
                && (shape == ShapeId::EMPTY
                    || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape)));
            if !fast_ok {
                let name = *vm.regs.get(base - 2)?;
                let atom = Atom(name.as_i32().unwrap_or_default() as u32);
                if !plain_object::allows_any_answer(vm, target, atom)
                    && !(atom == Atom::LENGTH && plain_object::is_writable_dense_array(vm, target))
                {
                    return None;
                }
            }
            value
        }
        HAS_ARGS => {
            let present = ops::to_boolean(vm, value);
            if !present {
                let name = *vm.regs.get(base - 2)?;
                let atom = Atom(name.as_i32().unwrap_or_default() as u32);
                let grows = target
                    .as_object()
                    .is_some_and(|id| vm.heap.header(id).is_extensible());
                if !grows || !plain_object::allows_any_answer(vm, target, atom) {
                    return None;
                }
            }
            bool_value(present)
        }
        _ => {
            if ops::to_boolean(vm, value) {
                let name = *vm.regs.get(base - 2)?;
                let atom = Atom(name.as_i32().unwrap_or_default() as u32);
                if !plain_object::allows_any_answer(vm, target, atom)
                    && !(atom == Atom::LENGTH && plain_object::is_writable_dense_array(vm, target))
                {
                    return None;
                }
            } else if caller_strict {
                return None;
            }
            Value::UNDEFINED
        }
    };
    if let [.., caller, _] = vm.frames.as_mut_slice() {
        caller.set_reg_end(caller.reg_end() - NOTE as u32);
    }
    Some(answer)
}

/// Takes the note from the caller of the trap on top. A return and an exception both do this, as
/// a loop that catches the exception would otherwise make its frame longer each time.
#[inline(never)]
pub(crate) fn drop_note(vm: &mut Vm) {
    if let [.., caller, _] = vm.frames.as_mut_slice() {
        caller.set_reg_end(caller.reg_end() - NOTE as u32);
    }
}

/// Turns what a trap returned into the result of the instruction that ran it, or into an error
/// when the target or the assignment rules that out.
#[inline(never)]
pub(crate) fn finish_trap(vm: &mut Vm, frame: CallFrame, value: Value) -> Result<Value, JsError> {
    let base = frame.reg_base() as usize;
    let [target, name, assigned] = [3, 2, 1].map(|below| vm.regs[base - below]);
    drop_note(vm);
    let atom = Atom(name.as_i32().unwrap_or_default() as u32);
    let host = &mut crate::DefaultHost;
    match frame.argc() {
        HAS_ARGS => {
            let present = ops::to_boolean(vm, value);
            checks::has(vm, host, target, atom, present)?;
            Ok(bool_value(present))
        }
        GET_ARGS => {
            checks::get(vm, host, target, atom, value)?;
            Ok(value)
        }
        _ if ops::to_boolean(vm, value) => {
            checks::set(vm, host, target, atom, assigned)?;
            Ok(Value::UNDEFINED)
        }
        _ if caller_is_strict(vm) => Err(refused_by_proxy(vm, "set", atom)),
        _ => Ok(Value::UNDEFINED),
    }
}

fn caller_is_strict(vm: &Vm) -> bool {
    let caller = vm.frames.iter().rev().nth(1);
    caller.is_some_and(|frame| frame.has_flag(FRAME_IS_STRICT))
}

#[cfg(test)]
#[path = "trap_tests.rs"]
mod tests;
