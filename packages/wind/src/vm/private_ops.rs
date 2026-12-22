// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended opcodes for runtime private-name keys.

use super::Vm;
use super::call_cold::{self, PRIVATE_KEY_BIT, PRIVATE_SYMBOL_BIT, PrivateFailure, PrivateFault};
use super::call_text::with_site;
use super::cold_ops::{error_outcome, read_reg, set_dest};
use super::property::{bump_proto_if_needed, find_private, is_callable, type_error, write_own_slot};
use crate::atom::{Atom, AtomTable};
use crate::builtins::describe::value_text;
use crate::compiler::bytecode::ExtOp;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::parser::ast::{BinaryOp, ExprKind, MemberProp};
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, SymbolId, Value};
use super::ExtOutcome;

pub(super) fn exec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    arg0: u16,
    payload: u32,
    instr_pc: u32,
    base: usize,
) -> ExtOutcome {
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let b2 = (payload >> 16) as u8;
    let mode = (payload >> 24) as u8;
    match op {
        ExtOp::CreatePrivateKey => create_key(vm, dst, base, instr_pc),
        ExtOp::GetPrivateKey => get_key(vm, host, dst, b0, b1, base, instr_pc),
        ExtOp::SetPrivateKey => set_key(vm, host, b0, b1, b2, base, instr_pc),
        ExtOp::HasPrivateKey => has_key(vm, dst, b0, b1, base, instr_pc),
        ExtOp::DefinePrivateKey => define_key(vm, b0, b1, b2, mode, base, instr_pc),
        _ => ExtOutcome::Unhandled,
    }
}

fn key_atom(key: Value) -> Result<Atom, JsError> {
    let n = key
        .as_i32()
        .filter(|&n| n >= 0)
        .map(|n| n as u32)
        .filter(|&n| n < PRIVATE_KEY_BIT)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "invalid private key"))?;
    Ok(Atom::from_symbol(SymbolId(
        PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT | n,
    )))
}

fn create_key(vm: &mut Vm, dst: u8, base: usize, instr_pc: u32) -> ExtOutcome {
    let n = vm.next_private_key;
    if n >= PRIVATE_KEY_BIT {
        let error = JsError::new(ErrorKind::InternalError, "private key space exhausted");
        return error_outcome(vm, instr_pc, error);
    }
    vm.next_private_key = n + 1;
    set_dest(vm, base + usize::from(dst), Value::from_i32(n as i32));
    ExtOutcome::Continue
}

fn get_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dst: u8,
    obj: u8,
    key: u8,
    base: usize,
    instr_pc: u32,
) -> ExtOutcome {
    let atom = match key_atom(read_reg(vm, base, key)) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let target = read_reg(vm, base, obj);
    match get_private_split(vm, host, target, atom) {
        Ok(value) => {
            set_dest(vm, base + usize::from(dst), value);
            ExtOutcome::Continue
        }
        Err(failure) => {
            let error = named(vm, instr_pc, failure, Verb::Read, target);
            error_outcome(vm, instr_pc, error)
        }
    }
}

fn set_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: u8,
    key: u8,
    value_reg: u8,
    base: usize,
    instr_pc: u32,
) -> ExtOutcome {
    let atom = match key_atom(read_reg(vm, base, key)) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let target = read_reg(vm, base, obj);
    let value = read_reg(vm, base, value_reg);
    match set_private_split(vm, host, target, atom, value) {
        Ok(_) => ExtOutcome::Continue,
        Err(failure) => {
            let error = named(vm, instr_pc, failure, Verb::Write, target);
            error_outcome(vm, instr_pc, error)
        }
    }
}

fn has_key(vm: &mut Vm, dst: u8, obj: u8, key: u8, base: usize, instr_pc: u32) -> ExtOutcome {
    let atom = match key_atom(read_reg(vm, base, key)) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let target = read_reg(vm, base, obj);
    match has_private_split(vm, target, atom) {
        Ok(result) => {
            let value = if result { Value::TRUE } else { Value::FALSE };
            set_dest(vm, base + usize::from(dst), value);
            ExtOutcome::Continue
        }
        Err(failure) => {
            let error = named(vm, instr_pc, failure, Verb::Has, target);
            error_outcome(vm, instr_pc, error)
        }
    }
}

fn define_key(
    vm: &mut Vm,
    obj: u8,
    key: u8,
    value_reg: u8,
    mode: u8,
    base: usize,
    instr_pc: u32,
) -> ExtOutcome {
    let atom = match key_atom(read_reg(vm, base, key)) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let target = read_reg(vm, base, obj);
    let Some(id) = target.as_object() else {
        return error_outcome(vm, instr_pc, super::property::type_error("not an object"));
    };
    let value = read_reg(vm, base, value_reg);
    let result = match mode {
        0 | 1 => {
            if super::property::own_private(vm, id, atom).is_some() {
                Err(super::property::type_error(
                    "Cannot initialize private member twice on the same object",
                ))
            } else {
                let flags = if mode == 0 {
                    PropertyFlags::DEFAULT
                } else {
                    PropertyFlags::NONE
                };
                call_cold::def_private(vm, id, atom, value, flags)
            }
        }
        2 => call_cold::def_accessor(vm, id, atom, value, Value::UNDEFINED),
        3 => call_cold::def_accessor(vm, id, atom, Value::UNDEFINED, value),
        _ => Err(JsError::new(
            ErrorKind::InternalError,
            "invalid private member mode",
        )),
    };
    match result {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

enum Verb {
    Read,
    Write,
    Has,
}

pub(super) fn get_private_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    get_private_split(vm, host, recv, atom).map_err(|failure| present_failure(failure, Verb::Read))
}

fn get_private_split(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, PrivateFailure> {
    if call_cold::hidden_private(vm, atom) {
        return super::property_cold::get_hidden_private(vm, host, recv, atom)
            .map_err(PrivateFailure::Thrown);
    }
    let (_, (flags, value, _)) = call_cold::private_owner(vm, recv, atom)?;
    if flags.is_accessor() {
        if !is_callable(vm, value) {
            return Err(PrivateFailure::Fault(PrivateFault::NoGetter));
        }
        return vm
            .call_value(value, recv, &[], host)
            .map_err(PrivateFailure::Thrown);
    }
    Ok(value)
}

pub(super) fn set_private_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
) -> Result<bool, JsError> {
    set_private_split(vm, host, target, atom, value)
        .map_err(|failure| present_failure(failure, Verb::Write))
}

fn set_private_split(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
) -> Result<bool, PrivateFailure> {
    let (owner, (flags, _, setter)) = call_cold::private_owner(vm, target, atom)?;
    if flags.is_accessor() {
        if !is_callable(vm, setter) {
            return Err(PrivateFailure::Fault(PrivateFault::NoSetter));
        }
        vm.call_value(setter, target, &[value], host)
            .map_err(PrivateFailure::Thrown)?;
        return Ok(true);
    }
    if !flags.is_writable() {
        return Err(PrivateFailure::Fault(PrivateFault::NotWritable));
    }
    let header = vm.heap.header(owner);
    if header.shape == ShapeId::DICT {
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux)
            && let Some(slot) = dict.get_mut(atom)
        {
            slot.value = value;
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        write_own_slot(vm, owner, slot.offset, value).map_err(PrivateFailure::Thrown)?;
    }
    bump_proto_if_needed(vm, owner);
    Ok(true)
}

pub(super) fn has_private_member(vm: &Vm, value: Value, atom: Atom) -> Result<bool, JsError> {
    has_private_split(vm, value, atom).map_err(|failure| present_failure(failure, Verb::Has))
}

fn has_private_split(vm: &Vm, value: Value, atom: Atom) -> Result<bool, PrivateFailure> {
    let id = value
        .as_object()
        .ok_or(PrivateFailure::Fault(PrivateFault::NoBrand))?;
    Ok(find_private(vm, id, atom).is_some())
}

fn present_failure(failure: PrivateFailure, verb: Verb) -> JsError {
    match failure {
        PrivateFailure::MissingSuper => super::known_error::missing_super(),
        PrivateFailure::Thrown(error) => error,
        PrivateFailure::Fault(fault) => type_error(present_fault_text(fault, verb)),
    }
}

fn present_fault_text(fault: PrivateFault, verb: Verb) -> &'static str {
    match (verb, fault) {
        (Verb::Read, PrivateFault::NoGetter) => "Cannot read private member which has no getter",
        (Verb::Read, _) => {
            "Cannot read private member from an object whose class did not declare it"
        }
        (Verb::Write, PrivateFault::NoSetter) => "Cannot write private member which has no setter",
        (Verb::Write, PrivateFault::NotWritable) => "Cannot write to readonly private member",
        (Verb::Write, _) => {
            "Cannot write private member to an object whose class did not declare it"
        }
        (Verb::Has, _) => "private in",
    }
}

fn named(
    vm: &mut Vm,
    instr_pc: u32,
    failure: PrivateFailure,
    verb: Verb,
    target: Value,
) -> JsError {
    let fault = match failure {
        PrivateFailure::MissingSuper => return super::known_error::missing_super(),
        PrivateFailure::Thrown(error) => return error,
        PrivateFailure::Fault(fault) => fault,
    };
    if target.is_empty() {
        return super::known_error::missing_super();
    }
    type_error(&fault_message(vm, instr_pc, fault, verb, target))
}

fn fault_message(
    vm: &mut Vm,
    instr_pc: u32,
    fault: PrivateFault,
    verb: Verb,
    target: Value,
) -> String {
    let name = member_name(vm, instr_pc);
    match (verb, fault, name) {
        (Verb::Read, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot read private member {name} from an object whose class did not declare it"
        ),
        (Verb::Write, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot write private member {name} to an object whose class did not declare it"
        ),
        (Verb::Read, PrivateFault::NoGetter, Some(name)) => {
            format!("'{name}' was defined without a getter")
        }
        (Verb::Write, PrivateFault::NoSetter, Some(name)) => {
            format!("'{name}' was defined without a setter")
        }
        (Verb::Write, PrivateFault::NotWritable, Some(name)) => {
            format!("Private method '{name}' is not writable")
        }
        (Verb::Has, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot use 'in' operator to search for '{name}' in {}",
            value_text(vm, target)
        ),
        (Verb::Has, PrivateFault::NoBrand, None) => format!(
            "Cannot use 'in' operator to search for a private name in {}",
            value_text(vm, target)
        ),
        (verb, fault, _) => present_fault_text(fault, verb).to_owned(),
    }
}

fn member_name(vm: &mut Vm, instr_pc: u32) -> Option<String> {
    with_site(vm, instr_pc, |site| {
        let mut expr = site.expr;
        loop {
            expr = match site.arena.expr(expr).kind {
                ExprKind::Paren { inner } => inner,
                ExprKind::Call { callee, .. } => callee,
                ExprKind::Assign { target, .. } => target,
                ExprKind::Update { arg, .. } => arg,
                ExprKind::Binary {
                    op: BinaryOp::In,
                    left,
                    ..
                } => left,
                ExprKind::Member {
                    property: MemberProp::Private(atom),
                    ..
                }
                | ExprKind::PrivateName(atom) => {
                    return Some(private_name_text(site.atoms, atom));
                }
                _ => return None,
            };
        }
    })?
}

fn private_name_text(atoms: &AtomTable, atom: Atom) -> String {
    let raw = atoms.resolve(atom).unwrap_or("");
    format!("#{}", raw.trim_start_matches('#'))
}

#[cfg(test)]
#[path = "private_ops_tests.rs"]
mod tests;
