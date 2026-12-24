// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};

use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, NO_RESULT};
use super::super::super::ic::{
    GETTER_SLOTS, accessor_target_at, note_getter_miss, pic_accessor_slot, proto_accessor,
};
use super::super::super::property::atom_key_value;
use super::super::super::{Vm, plain_object};
use super::super::start::{self, Place, Target, find_plain};
use super::super::trap::{NOTE, answers_itself, atom_note};

/// Enters a cached JS getter or proxy `get` trap from `GetPropIc`, returning `None` on any miss
/// so `packed::read_prop_ic` runs safe points, cache fills, native getters, or errors.
#[inline(never)]
pub(crate) fn enter_prop_get_fast(
    vm: &mut Vm,
    cache: &InlineCache,
    obj: Value,
    dest: u8,
    resume_pc: u32,
) -> Option<Resume> {
    let id = obj.as_object()?;
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let header = vm.heap.header(id);
    if cache.aux == IcKind::Accessor as u32
        && cache.slot_or_pic < GETTER_SLOTS
        && header.shape == cache.shape
    {
        let Some(target) = accessor_target_at(vm, header, id, cache.atom, cache.slot_or_pic, false)
        else {
            note_getter_miss(vm);
            return None;
        };
        return Some(push_accessor(
            vm,
            &target,
            obj,
            None,
            u16::from(dest),
            resume_pc,
        ));
    }
    if header.kind == ObjectKind::Proxy {
        return enter_proxy_get(vm, obj, header.payload as u32, cache.atom, dest, resume_pc);
    }
    enter_multi_accessor(vm, cache, id, obj, None, u16::from(dest), resume_pc)
}

/// Enters a cached JS setter from `SetPropIc`, returning `None` on any miss or global target
/// so `packed::set_prop_ic` handles safe points, definitions, strict errors, and cache fills.
#[inline(never)]
pub(crate) fn enter_prop_set_fast(
    vm: &mut Vm,
    cache: &InlineCache,
    target_val: Value,
    value: Value,
    resume_pc: u32,
) -> Option<Resume> {
    let id = target_val.as_object()?;
    if vm.global_object == Some(id) {
        return None;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let header = vm.heap.header(id);
    if cache.aux == IcKind::Accessor as u32
        && cache.slot_or_pic < GETTER_SLOTS
        && header.shape == cache.shape
    {
        let Some(target) = accessor_target_at(vm, header, id, cache.atom, cache.slot_or_pic, true)
        else {
            note_getter_miss(vm);
            return None;
        };
        return Some(push_accessor(
            vm,
            &target,
            target_val,
            Some(value),
            NO_RESULT,
            resume_pc,
        ));
    }
    enter_multi_accessor(vm, cache, id, target_val, Some(value), NO_RESULT, resume_pc)
}

#[cold]
#[inline(never)]
#[optimize(size)]
#[allow(clippy::too_many_arguments)]
fn enter_multi_accessor(
    vm: &mut Vm,
    cache: &InlineCache,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> Option<Resume> {
    let kind = cache.aux & 0xFF;
    let is_setter = argument.is_some();
    if kind == IcKind::Polymorphic as u32 {
        let header = vm.heap.header(id);
        let chunk = vm.frames.last()?.chunk;
        let slot = pic_accessor_slot(vm, chunk, cache.slot_or_pic, header.shape)?;
        let Some(target) = accessor_target_at(vm, header, id, cache.atom, slot, is_setter) else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return None;
        };
        return Some(push_accessor(vm, &target, obj, argument, dest, resume_pc));
    }
    if kind != IcKind::Megamorphic as u32 || cache.aux_meta() == 0 {
        return None;
    }
    let found = proto_accessor(vm, id, cache.atom, true)
        .filter(|acc| acc.getter.to_bits() != acc.setter.to_bits())?;
    let func = if is_setter {
        found.setter
    } else {
        found.getter
    };
    let target = find_plain(vm, func.as_object()?)?;
    Some(push_accessor(vm, &target, obj, argument, dest, resume_pc))
}

#[inline(always)]
fn push_accessor(
    vm: &mut Vm,
    target: &Target,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> Resume {
    // Read the base and update the caller's pc in one frame lookup.
    let base = match vm.frames.last_mut() {
        Some(caller) => {
            let base = caller.reg_end as usize;
            caller.pc = resume_pc;
            base
        }
        None => 0,
    };
    let place = Place {
        ret_dst: dest,
        ..Place::new(base, usize::from(argument.is_some()))
    };
    let frame = start::push(vm, target, place);
    if let Some(register) = vm.regs.get_mut(base) {
        *register = object;
    }
    if let Some(arg) = argument
        && let Some(register) = vm.regs.get_mut(base + 1)
    {
        *register = arg;
    }
    Resume::at_code(vm, &frame, target.code)
}

#[inline(never)]
fn enter_proxy_get(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    dest: u8,
    resume_pc: u32,
) -> Option<Resume> {
    if is_private_atom(atom) {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read_get_trap(vm, payload, data)??;
    let target = find_plain(vm, trap.as_object()?)?;
    let key_value = atom_key_value(vm, atom);
    let below = match vm.frames.last_mut() {
        Some(caller) => {
            let below = caller.reg_end as usize;
            caller.reg_end = (below + NOTE) as u32;
            caller.pc = resume_pc;
            below
        }
        None => 0,
    };
    let base = below + NOTE;
    let place = Place {
        ret_dst: u16::from(dest),
        flags: FRAME_IS_TRAP,
        ..Place::new(base, 3)
    };
    let frame = start::push(vm, &target, place);
    // The trap note and the frame's receiver and arguments sit next to each other;
    // write them with one bounds check instead of two.
    const SAVED: usize = NOTE + 4;
    if let Some(saved) = vm
        .regs
        .get_mut(below..)
        .and_then(|registers| registers.first_chunk_mut::<SAVED>())
    {
        *saved = [
            data.target,
            atom_note(atom),
            Value::UNDEFINED,
            data.handler,
            data.target,
            key_value,
            proxy,
        ];
    }
    Some(Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
#[path = "prop_enter_tests.rs"]
mod tests;
