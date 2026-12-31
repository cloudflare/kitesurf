// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Global accesses that have to look their name up. Each one leaves the slot of the binding in
//! its instruction when it can, so that the next run needs no lookup.

use alloc::format;

use super::super::{OpResult, exception, frame::FRAME_IS_STRICT};
use super::direct_eval::{self, GlobalLookup};
use super::{chunk_atom, read_reg, set_dest, top_chunk};
use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, decode_a, decode_bx, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

#[optimize(size)]
fn atom_at(vm: &mut Vm, index: u16) -> Result<Atom, JsError> {
    let chunk = top_chunk(vm);
    let chunk = chunk.ok_or_else(|| JsError::new(ErrorKind::InternalError, "no active frame"))?;
    chunk_atom(vm, chunk, index)
}

/// Runs `GetGlobalIc`, and `GetGlobalSlot` when its slot is empty. An emptied slot still has
/// the name of its binding, which may be in another slot by now.
#[optimize(size)]
pub(in crate::vm) fn read_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    instr_pc: u32,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::GlobalMiss);
    let index = decode_bx(word);
    let resolved = decode_op(word) == Opcode::GetGlobalSlot;
    let known = resolved
        .then(|| {
            vm.globals
                .get(usize::from(index))
                .map(|binding| binding.atom)
        })
        .flatten();
    let atom = match known {
        Some(atom) => Ok(atom),
        None => atom_at(vm, index),
    };
    let atom = match atom {
        Ok(atom) => atom,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    if let Some(slot) = vm.slot_to_hold(atom) {
        let dest = decode_a(word);
        let value = vm.global_at(slot);
        if vm.hold_global(instr_pc, Opcode::GetGlobalSlot, dest, slot) {
            set_dest(vm, vm.top_reg_base() + usize::from(dest), value);
            crate::vm::call::store_pc(vm, instr_pc + 1);
            return OpResult::Caught;
        }
        return OpResult::Value(value);
    }
    let error = match direct_eval::lookup_global(vm, host, atom) {
        Ok(GlobalLookup::Value(value)) => return OpResult::Value(value),
        Ok(GlobalLookup::Tdz) => direct_eval::tdz_error(vm, atom),
        Ok(GlobalLookup::Missing) => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>");
            JsError::new(ErrorKind::ReferenceError, format!("{name} is not defined"))
        }
        Err(error) => error,
    };
    exception::raise_error(vm, instr_pc, error)
}

/// Runs `SetGlobalIc`, and `SetGlobalSlot` when its slot cannot take the value. `index` is the
/// index of the name in the running chunk.
#[optimize(size)]
pub(in crate::vm) fn write_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reg: u8,
    index: u16,
    instr_pc: u32,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::GlobalMiss);
    let atom = match atom_at(vm, index) {
        Ok(atom) => atom,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let value = read_reg(vm, vm.top_reg_base(), reg);
    if let Some(slot) = vm.slot_to_hold(atom)
        && store(vm, atom, slot, value)
    {
        if vm.hold_global(instr_pc, Opcode::SetGlobalSlot, reg, slot) {
            crate::vm::call::store_pc(vm, instr_pc + 2);
            return OpResult::Caught;
        }
        return OpResult::Value(value);
    }
    let strict = vm
        .frames
        .last()
        .is_some_and(|frame| frame.has_flag(FRAME_IS_STRICT));
    let roots = vm.enter_roots();
    let written = direct_eval::assign_global_identifier(vm, host, atom, value, strict);
    vm.exit_roots(roots);
    match written {
        Ok(_) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Dispatches `ExtOp::SetGlobalIc` to lexical initialization or normal global assignment.
/// Keeps initialization out of quickening while reusing `write_global` for assignments.
#[optimize(size)]
pub(super) fn set_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    arg0: u16,
    index: u16,
    instr_pc: u32,
    base: usize,
) -> Result<super::ExtOutcome, JsError> {
    let reg = arg0 as u8;
    if arg0 & crate::compiler::bytecode::SET_GLOBAL_INIT != 0 {
        let atom = atom_at(vm, index)?;
        let value = read_reg(vm, base, reg);
        direct_eval::init_global_lexical(vm, atom, value)?;
        return Ok(super::ExtOutcome::Continue);
    }
    Ok(super::from_op_result(write_global(
        vm, host, reg, index, instr_pc,
    )))
}

#[optimize(size)]
fn store(vm: &mut Vm, atom: Atom, slot: u16, value: Value) -> bool {
    if direct_eval::is_constant_global(vm, atom) {
        return false;
    }
    if vm.set_global_at(slot, value) {
        return true;
    }
    let bare = direct_eval::is_lexical_global(vm, atom) || vm.is_module_slot_atom(atom);
    vm.locate_global(slot, bare) && vm.set_global_at(slot, value)
}
