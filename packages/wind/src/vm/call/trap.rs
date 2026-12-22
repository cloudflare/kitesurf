// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the traps of proxies in the current interpreter loop, like accessors. The answer of a trap
//! can contradict its target, so its frame comes with a note of what the return has to check.

use crate::atom::Atom;
use crate::builtins::proxy::checks;
use crate::compiler::bytecode::{ElemIndex, ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::error::JsError;
use crate::heap::{ObjectKind, ProxyData};
use crate::value::{ShapeId, Value};

use super::super::call_cold::is_private_atom;
use super::super::dispatch::bool_value;
use super::super::frame::{CallFrame, FRAME_IS_STRICT, FRAME_IS_TRAP, MAX_CALL_DEPTH, NO_RESULT};
use super::super::property::atom_key_value;
use super::super::property_errors::refused_by_proxy;
use super::super::{OpResult, Vm, ops, plain_object};
use super::body_of;
use super::start::{self, Place, find_plain};

/// The target, the name and what `set` assigns. A trap may assign to its parameters, so the
/// caller gets registers of its own for these, right below the frame of the trap.
const NOTE: usize = 3;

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
    fn of(vm: &Vm, instr_pc: u32) -> Option<Self> {
        let code = &body_of(vm, vm.frames.last()?.chunk).ok()?.code;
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

/// Finds the trap `name` of a proxy for an access to `atom`. The outer `None` means that this or
/// the check afterwards may call something, which only the general path is prepared for.
fn trap_of(vm: &Vm, proxy: Value, name: Atom, atom: Atom) -> Option<(ProxyData, Option<Value>)> {
    let (kind, payload, _) = vm.heap.callee_words(proxy.as_object()?);
    if kind != ObjectKind::Proxy || is_private_atom(atom) {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read(vm, data.handler.as_object()?, name)?;
    Some((data, trap.filter(|trap| !trap.is_nullish())))
}

/// Whether the own properties of `target` are in the heap. The embedder has those of its objects
/// and of some typed arrays, and another proxy has traps of its own.
fn answers_itself(vm: &Vm, target: Value) -> bool {
    target.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.shape != ShapeId::PROXY
            && !matches!(
                header.kind,
                ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray
            )
    })
}

/// Pushes the frame of a trap, above the registers of the note. `None` leaves everything as it was,
/// for functions that do more than to run a frame.
fn push<const N: usize>(
    vm: &mut Vm,
    data: ProxyData,
    trap: Value,
    args: [Value; N],
    note: [Value; NOTE],
    answer: Answer,
) -> Option<OpResult> {
    let callee = trap.as_object()?;
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let target = find_plain(vm, callee)?;
    let below = vm.register_top();
    let base = below + NOTE;
    vm.claim_registers(base);
    vm.regs[below..base].copy_from_slice(&note);
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = answer.resume_pc;
    }
    let place = Place {
        ret_dst: answer.dest,
        flags: FRAME_IS_TRAP,
        ..Place::new(base, N)
    };
    start::push(vm, &target, place);
    vm.regs[base] = data.handler;
    vm.regs[base + 1..=base + N].copy_from_slice(&args);
    Some(OpResult::Caught)
}

fn atom_note(atom: Atom) -> Value {
    Value::from_i32(atom.0 as i32)
}

/// Reads `proxy[atom]`. `Caught` lets the loop continue in the trap, and `None` has changed
/// nothing. The callers know the kind of the object, and all others must not pay for this.
#[inline(never)]
pub(crate) fn enter_get(vm: &mut Vm, proxy: Value, atom: Atom, instr_pc: u32) -> Option<OpResult> {
    let (data, trap) = trap_of(vm, proxy, Atom::GET, atom)?;
    let Some(trap) = trap else {
        let found = plain_object::read(vm, data.target.as_object()?, atom)?;
        return Some(OpResult::Value(found.unwrap_or(Value::UNDEFINED)));
    };
    let answer = Answer::of(vm, instr_pc)?;
    let args = [data.target, atom_key_value(vm, atom), proxy];
    let note = [data.target, atom_note(atom), Value::UNDEFINED];
    push(vm, data, trap, args, note, answer)
}

/// Assigns `proxy[atom] = value`. A proxy without the trap is left to the general path, which
/// then assigns to the target.
#[inline(never)]
pub(crate) fn enter_set(
    vm: &mut Vm,
    proxy: Value,
    atom: Atom,
    value: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let (data, trap) = trap_of(vm, proxy, Atom::SET, atom)?;
    let trap = trap?;
    let answer = Answer::of(vm, instr_pc)?;
    let args = [data.target, atom_key_value(vm, atom), value, proxy];
    let note = [data.target, atom_note(atom), value];
    push(vm, data, trap, args, note, answer)
}

#[inline(never)]
pub(crate) fn enter_has(vm: &mut Vm, proxy: Value, key: Value, instr_pc: u32) -> Option<OpResult> {
    let atom = key_of_proxy(vm, proxy, key)?;
    let (data, trap) = trap_of(vm, proxy, Atom::HAS, atom)?;
    let Some(trap) = trap else {
        let found = plain_object::read(vm, data.target.as_object()?, atom)?;
        return Some(OpResult::Value(bool_value(found.is_some())));
    };
    let answer = Answer::of(vm, instr_pc)?;
    let args = [data.target, atom_key_value(vm, atom)];
    let note = [data.target, atom_note(atom), Value::UNDEFINED];
    push(vm, data, trap, args, note, answer)
}

pub(crate) fn enter_get_element(
    vm: &mut Vm,
    proxy: Value,
    key: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let atom = key_of_proxy(vm, proxy, key)?;
    enter_get(vm, proxy, atom, instr_pc)
}

pub(crate) fn enter_set_element(
    vm: &mut Vm,
    proxy: Value,
    key: Value,
    value: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let atom = key_of_proxy(vm, proxy, key)?;
    enter_set(vm, proxy, atom, value, instr_pc)
}

/// The name that `key` stands for, if `object` is a proxy. A key that is an object has to be
/// converted first, which can run code of the page.
fn key_of_proxy(vm: &mut Vm, object: Value, key: Value) -> Option<Atom> {
    if vm.heap.kind_of(object.as_object()?) != ObjectKind::Proxy {
        return None;
    }
    if let Some(symbol) = key.as_symbol() {
        return Some(Atom::from_symbol(symbol));
    }
    let text = match key.as_i32() {
        Some(_) => vm.heap.strings.primitive_text(key)?,
        None => key.as_string()?,
    };
    Some(ops::string_to_atom(vm, text))
}

/// Takes the note from the caller of the trap on top. A return and an exception both do this, as
/// a loop that catches the exception would otherwise make its frame longer each time.
#[inline(never)]
pub(crate) fn drop_note(vm: &mut Vm) {
    if let [.., caller, _] = vm.frames.as_mut_slice() {
        caller.reg_end -= NOTE as u32;
    }
}

/// Turns what a trap returned into the result of the instruction that ran it, or into an error
/// when the target or the assignment rules that out.
#[inline(never)]
pub(crate) fn finish_trap(vm: &mut Vm, frame: CallFrame, value: Value) -> Result<Value, JsError> {
    let base = frame.reg_base as usize;
    let [target, name, assigned] = [3, 2, 1].map(|below| vm.regs[base - below]);
    drop_note(vm);
    let atom = Atom(name.as_i32().unwrap_or_default() as u32);
    let host = &mut crate::DefaultHost;
    match frame.argc {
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
