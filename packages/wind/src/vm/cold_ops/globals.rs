// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Global accesses that have to look their name up. Each one leaves the slot of the binding in
//! its instruction when it can, so that the next run needs no lookup.

use super::super::{OpResult, exception, frame::FRAME_IS_STRICT};
use super::direct_eval::{self, GlobalLookup};
use super::{chunk_atom, read_reg, top_chunk};
use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, decode_a, decode_bx, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::module::namespace::is_module_slot;
use crate::value::Value;
use crate::vm::Vm;

fn atom_at(vm: &Vm, index: u16) -> Result<Atom, JsError> {
    let chunk = top_chunk(vm);
    let chunk = chunk.ok_or_else(|| JsError::new(ErrorKind::InternalError, "no active frame"))?;
    chunk_atom(vm, chunk, index)
}

/// Runs `GetGlobalIc`, and `GetGlobalSlot` when its slot is empty. An emptied slot still has
/// the name of its binding, which may be in another slot by now.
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
    let atom = match vm.globals.get(usize::from(index)) {
        Some(binding) if resolved => Ok(binding.atom),
        _ => atom_at(vm, index),
    };
    let atom = match atom {
        Ok(atom) => atom,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    if let Some(slot) = vm.slot_to_hold(atom) {
        vm.hold_global(instr_pc, Opcode::GetGlobalSlot, decode_a(word), slot);
        return OpResult::Value(vm.global_at(slot));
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
        vm.hold_global(instr_pc, Opcode::SetGlobalSlot, reg, slot);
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

fn store(vm: &mut Vm, atom: Atom, slot: u16, value: Value) -> bool {
    if vm.set_global_at(slot, value) {
        return true;
    }
    let bare = direct_eval::is_lexical_global(vm, atom)
        || vm.atoms.resolve(atom).is_some_and(is_module_slot);
    vm.locate_global(slot, bare) && vm.set_global_at(slot, value)
}

/// A declaration can go to an eval scope, which then comes before the binding, or it can turn a
/// property of the global object into a lexical variable. Resolved accesses must notice both.
pub(super) fn after_declaration(vm: &mut Vm, atom: Atom) {
    if direct_eval::ephemeral_binding(vm, atom).is_some() {
        vm.shadow_global(atom);
    } else {
        vm.forget_place(atom);
    }
}
