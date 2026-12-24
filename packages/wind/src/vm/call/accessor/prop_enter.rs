// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{Entry, IcKind, InlineCache};
use crate::heap::ObjectKind;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, MAX_CALL_DEPTH, NO_RESULT};
use super::super::super::ic::{
    GETTER_SLOTS, accessor_target_at, accessor_target_ordinary, getter_pair_base,
    is_absent_in_shape, note_getter_miss, pic_accessor_slot, place, proto_accessor,
    record_accessor,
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
    dest: u16,
    resume_pc: u32,
) -> Option<Resume> {
    let id = obj.as_object()?;
    let slot_aux = cache.slot_aux;
    let slot = (slot_aux >> 32) as u32;
    if slot_aux as u32 != IcKind::Accessor as u32 || slot >= GETTER_SLOTS {
        let &[_, g1] = vm.heap.cells.get(id.raw() as usize..)?.first_chunk::<2>()?;
        if ((g1[1] >> 16) & 0xFF) == ObjectKind::Proxy as u64 {
            return enter_proxy_get(vm, obj, g1[0] as u32, cache.atom, dest, resume_pc);
        }
        return enter_prop_other(vm, cache, id, obj, None, dest, resume_pc);
    }
    let Some(&[g0, g1]) = vm.heap.cells.get(id.raw() as usize..id.raw() as usize + 2) else {
        return None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    if word0 as u32 != cache.shape.0 {
        return if kind == ObjectKind::Proxy as u64 {
            enter_proxy_get(vm, obj, g1[0] as u32, cache.atom, dest, resume_pc)
        } else {
            None
        };
    }
    if kind != ObjectKind::Ordinary as u64 {
        return if kind == ObjectKind::Proxy as u64 {
            enter_proxy_get(vm, obj, g1[0] as u32, cache.atom, dest, resume_pc)
        } else {
            enter_prop_other(vm, cache, id, obj, None, dest, resume_pc)
        };
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let base = caller.reg_end() as usize;
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, false) else {
        note_getter_miss(vm);
        return None;
    };
    Some(push_accessor_known(
        vm, &target, obj, None, dest, base, resume_pc,
    ))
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
    let slot_aux = cache.slot_aux;
    let slot = (slot_aux >> 32) as u32;
    if slot_aux as u32 != IcKind::Accessor as u32 || slot >= GETTER_SLOTS {
        return enter_prop_other(vm, cache, id, target_val, Some(value), NO_RESULT, resume_pc);
    }
    let Some(&[g0, g1]) = vm.heap.cells.get(id.raw() as usize..id.raw() as usize + 2) else {
        return None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    if word0 as u32 != cache.shape.0 {
        return None;
    }
    if kind != ObjectKind::Ordinary as u64 {
        return enter_prop_other(vm, cache, id, target_val, Some(value), NO_RESULT, resume_pc);
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let base = caller.reg_end() as usize;
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, true) else {
        note_getter_miss(vm);
        return None;
    };
    Some(push_accessor_known(
        vm,
        &target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        resume_pc,
    ))
}

fn enter_prop_other(
    vm: &mut Vm,
    cache: &InlineCache,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> Option<Resume> {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let base = caller.reg_end() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(id.raw() as usize..id.raw() as usize + 2) else {
        return None;
    };
    let word0 = g0[0];
    let shape = ShapeId(word0 as u32);
    let kind_raw = (g1[1] >> 16) & 0xFF;
    let is_setter = argument.is_some();
    if cache.aux() == IcKind::Accessor as u32
        && cache.slot_or_pic() < GETTER_SLOTS
        && shape == cache.shape
    {
        let Some(target) = accessor_target_at(
            vm,
            vm.heap.header(id),
            id,
            cache.atom,
            cache.slot_or_pic(),
            is_setter,
        ) else {
            note_getter_miss(vm);
            return None;
        };
        return Some(push_accessor_known(
            vm, &target, obj, argument, dest, base, resume_pc,
        ));
    }
    let kind = cache.aux() & 0xFF;
    if kind == IcKind::Polymorphic as u32 {
        let slot = pic_accessor_slot(cache.slot_or_pic(), shape)?;
        let target = if kind_raw == ObjectKind::Ordinary as u64 {
            accessor_target_ordinary(vm, word0, id, cache.atom, slot, is_setter)
        } else {
            accessor_target_at(vm, vm.heap.header(id), id, cache.atom, slot, is_setter)
        };
        let Some(target) = target else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return None;
        };
        return Some(push_accessor_known(
            vm, &target, obj, argument, dest, base, resume_pc,
        ));
    }
    if kind != IcKind::Megamorphic as u32 || cache.aux_meta() == 0 {
        return None;
    }
    let target = if kind_raw == ObjectKind::Ordinary as u64 {
        probe_ordinary_accessor(vm, id, word0, shape, cache.atom, is_setter, true)
    } else {
        None
    }
    .or_else(|| resolve_accessor_miss(vm, id, cache.atom, is_setter))?;
    Some(push_accessor_known(
        vm, &target, obj, argument, dest, base, resume_pc,
    ))
}

#[inline(always)]
fn probe_ordinary_accessor(
    vm: &mut Vm,
    id: ObjectId,
    word0: u64,
    shape: ShapeId,
    atom: Atom,
    is_setter: bool,
    use_last_absent: bool,
) -> Option<Target> {
    if atom == vm.atom_prototype {
        return None;
    }
    let absent = shape == ShapeId::EMPTY
        || (shape.is_dynamic()
            && if use_last_absent {
                is_absent_in_shape(vm, shape, atom)
            } else {
                place(vm, shape, atom).is_none()
            });
    if absent {
        let proto = ObjectId::from_raw((word0 >> 32) as u32)?;
        return accessor_target_ordinary(
            vm,
            word0,
            id,
            atom,
            getter_pair_base(proto.raw(), atom),
            is_setter,
        );
    }
    if shape == ShapeId::DICT {
        return accessor_target_ordinary(
            vm,
            word0,
            id,
            atom,
            getter_pair_base(id.raw(), atom),
            is_setter,
        );
    }
    None
}

#[cold]
#[inline(never)]
fn resolve_accessor_miss(vm: &mut Vm, id: ObjectId, atom: Atom, is_setter: bool) -> Option<Target> {
    let found = proto_accessor(vm, id, atom, true)
        .filter(|acc| acc.getter.to_bits() != acc.setter.to_bits())?;
    let func = if is_setter {
        found.setter
    } else {
        found.getter
    };
    let target = find_plain(vm, func.as_object()?)?;
    record_accessor(vm, id, atom, target, is_setter);
    Some(target)
}

#[inline(never)]
pub(crate) fn reflect_get_packed(
    vm: &mut Vm,
    window: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
    first: Value,
    second: Value,
) -> u64 {
    let Some(id) = first.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let atom = match second.as_symbol() {
        Some(symbol) => Atom::from_symbol(symbol),
        None => match second.as_string() {
            Some(text) => super::super::super::ops::string_to_atom(vm, text),
            None => return Value::EMPTY.to_bits(),
        },
    };
    if let Some(value) = plain_object::read_cached(vm, id, atom) {
        return value.to_bits();
    }
    let receiver = if argc >= 3 {
        vm.regs.get(window + 4).copied().unwrap_or(Value::UNDEFINED)
    } else {
        first
    };
    if enter_reflect_getter(vm, id, atom, receiver, a, resume_pc) {
        super::super::super::packed::Packed::from_call(super::super::super::CallOutcome::Pushed)
            .to_bits()
    } else {
        Value::EMPTY.to_bits()
    }
}

fn enter_reflect_getter(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    receiver: Value,
    dest: u8,
    resume_pc: u32,
) -> bool {
    if is_private_atom(atom) {
        return false;
    }
    let Some(caller) = vm.frames.last() else {
        return false;
    };
    if vm.frames.len() >= caller.call_depth(MAX_CALL_DEPTH) {
        return false;
    }
    let base = caller.reg_end() as usize;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || (header.elements.is_some()
            && super::super::super::property_cold::atom_index(vm, atom).is_some())
    {
        return false;
    }
    let proto = header.proto.map_or(0, ObjectId::raw);
    let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
    let target = probe_ordinary_accessor(vm, id, word0, header.shape, atom, false, false)
        .or_else(|| resolve_accessor_miss(vm, id, atom, false));
    let Some(target) = target else {
        return false;
    };
    if !receiver.is_object() && target.entry.has(Entry::CONVERTS_THIS) {
        return false;
    }
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    start::push(
        vm,
        &target,
        Place {
            ret_dst: u16::from(dest),
            ..Place::new(base, 0)
        },
    );
    vm.regs[base] = receiver;
    true
}

#[inline(always)]
fn push_accessor_known(
    vm: &mut Vm,
    target: &Target,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
) -> Resume {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(resume_pc, super::super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: dest,
        ..Place::new(base, usize::from(argument.is_some()))
    };
    let frame = start::push(vm, target, place);
    vm.regs[base] = object;
    if let Some(arg) = argument {
        vm.regs[base + 1] = arg;
    }
    Resume::at_code(vm, &frame, target.code)
}

#[inline(never)]
fn enter_proxy_get(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    dest: u16,
    resume_pc: u32,
) -> Option<Resume> {
    if is_private_atom(atom) {
        return None;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let below = caller.reg_end() as usize;
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    let trap = plain_object::read_get_trap(vm, payload, data)??;
    let target = find_plain(vm, trap.as_object()?)?;
    let key_value = atom_key_value(vm, atom);
    let base = below + NOTE;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_reg_end(base as u32);
        caller.set_pc_with_upvals_len(resume_pc, super::super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: dest,
        flags: FRAME_IS_TRAP,
        ..Place::new(base, 3)
    };
    let frame = start::push(vm, &target, place);
    if let Some(slots) = vm.regs[below..].first_chunk_mut::<7>() {
        *slots = [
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
