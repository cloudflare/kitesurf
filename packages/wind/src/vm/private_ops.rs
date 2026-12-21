// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended opcodes for runtime private-name keys.

use super::Vm;
use super::call_cold::{self, PRIVATE_KEY_BIT, PRIVATE_SYMBOL_BIT};
use super::cold_ops::{error_outcome, read_reg, set_dest};
use crate::atom::Atom;
use crate::compiler::bytecode::ExtOp;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{SymbolId, Value};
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
    match call_cold::get_private(vm, host, target, atom) {
        Ok(value) => {
            set_dest(vm, base + usize::from(dst), value);
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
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
    match call_cold::set_private(vm, host, target, atom, value) {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

fn has_key(vm: &mut Vm, dst: u8, obj: u8, key: u8, base: usize, instr_pc: u32) -> ExtOutcome {
    let atom = match key_atom(read_reg(vm, base, key)) {
        Ok(atom) => atom,
        Err(error) => return error_outcome(vm, instr_pc, error),
    };
    let target = read_reg(vm, base, obj);
    match call_cold::has_private(vm, target, atom) {
        Ok(result) => {
            let value = if result { Value::TRUE } else { Value::FALSE };
            set_dest(vm, base + usize::from(dst), value);
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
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
