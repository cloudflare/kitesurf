// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::heap::{ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, NO_RESULT};
use super::super::super::ic::{
    FastTarget, GETTER_SLOTS, accessor_target_at, accessor_target_ordinary, note_getter_miss,
    pic_accessor_slot, proto_accessor,
};
use super::super::super::property::atom_key_value;
use super::super::super::{OpResult, Vm, plain_object};
use super::super::start::{self, Place, Target, find_plain};
use super::super::trap::{NOTE, answers_itself, atom_note};
use super::call_native_accessor;

/// Result of an accessor fast-path attempt.
pub(crate) enum FastAccessor {
    Resume(Resume),
    Done(OpResult),
}

/// Enters a cached JS getter or proxy `get` trap from `GetPropIc`, returning `None` on any miss
/// so `packed::read_prop_ic` runs safe points, cache fills, native getters, or errors.
#[inline(never)]
pub(crate) fn enter_prop_get_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    obj: Value,
    dest: u8,
    instr_pc: u32,
) -> Option<FastAccessor> {
    let id = obj.as_object()?;
    let slot_aux = cache.slot_aux;
    let slot = (slot_aux >> 32) as u32;
    if slot_aux as u32 != IcKind::Accessor as u32 || slot >= GETTER_SLOTS {
        return enter_prop_other(vm, host, cache, id, obj, None, u16::from(dest), instr_pc);
    }
    let Some(&[g0, g1]) = vm.heap.cells.get(id.raw() as usize..id.raw() as usize + 2) else {
        return None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    if word0 as u32 != cache.shape.0 {
        return if kind == ObjectKind::Proxy as u64 {
            enter_prop_other(vm, host, cache, id, obj, None, u16::from(dest), instr_pc)
        } else {
            None
        };
    }
    if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
        return enter_prop_other(vm, host, cache, id, obj, None, u16::from(dest), instr_pc);
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let base = caller.reg_end as usize;
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, false) else {
        note_getter_miss(vm);
        return None;
    };
    enter_target_known(
        vm,
        host,
        target,
        obj,
        None,
        u16::from(dest),
        base,
        instr_pc,
        false,
    )
}

/// Enters a cached JS setter from `SetPropIc`, returning `None` on any miss or global target
/// so `packed::set_prop_ic` handles safe points, definitions, strict errors, and cache fills.
#[inline(never)]
pub(crate) fn enter_prop_set_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    target_val: Value,
    value: Value,
    instr_pc: u32,
) -> Option<FastAccessor> {
    let id = target_val.as_object()?;
    if vm.global_object == Some(id) {
        return None;
    }
    let slot_aux = cache.slot_aux;
    let slot = (slot_aux >> 32) as u32;
    if slot_aux as u32 != IcKind::Accessor as u32 || slot >= GETTER_SLOTS {
        return enter_prop_other(
            vm,
            host,
            cache,
            id,
            target_val,
            Some(value),
            NO_RESULT,
            instr_pc,
        );
    }
    let Some(&[g0, g1]) = vm.heap.cells.get(id.raw() as usize..id.raw() as usize + 2) else {
        return None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    if word0 as u32 != cache.shape.0 {
        return None;
    }
    if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
        return enter_prop_other(
            vm,
            host,
            cache,
            id,
            target_val,
            Some(value),
            NO_RESULT,
            instr_pc,
        );
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let base = caller.reg_end as usize;
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, true) else {
        note_getter_miss(vm);
        return None;
    };
    enter_target_known(
        vm,
        host,
        target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        instr_pc,
        true,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_prop_other(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    instr_pc: u32,
) -> Option<FastAccessor> {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let caller = vm.frames.last()?;
    if depth >= caller.call_depth(limit) {
        return None;
    }
    let header = vm.heap.header(id);
    if cache.aux() == IcKind::Accessor as u32
        && cache.slot_or_pic() < GETTER_SLOTS
        && header.shape == cache.shape
    {
        let is_setter = argument.is_some();
        let Some(target) =
            accessor_target_at(vm, header, id, cache.atom, cache.slot_or_pic(), is_setter)
        else {
            note_getter_miss(vm);
            return None;
        };
        return enter_target(vm, host, target, obj, argument, dest, instr_pc, is_setter);
    }
    if argument.is_none() && header.kind == ObjectKind::Proxy {
        return enter_proxy_get(
            vm,
            obj,
            header.payload as u32,
            cache.atom,
            dest as u8,
            instr_pc + 1,
        )
        .map(FastAccessor::Resume);
    }
    enter_multi_accessor(vm, host, cache, header, id, obj, argument, dest, instr_pc)
}

#[allow(clippy::too_many_arguments)]
fn enter_multi_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    header: ObjHeader,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    instr_pc: u32,
) -> Option<FastAccessor> {
    let kind = cache.aux() & 0xFF;
    let is_setter = argument.is_some();
    if kind == IcKind::Polymorphic as u32 {
        let chunk = vm.frames.last()?.chunk;
        let slot = pic_accessor_slot(vm, chunk, cache.slot_or_pic(), header.shape)?;
        let Some(target) = accessor_target_at(vm, header, id, cache.atom, slot, is_setter) else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return None;
        };
        return enter_target(vm, host, target, obj, argument, dest, instr_pc, is_setter);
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
    enter_target(
        vm,
        host,
        FastTarget::Js(target),
        obj,
        argument,
        dest,
        instr_pc,
        is_setter,
    )
}

/// Pushes a JS accessor frame or calls a stateless native accessor directly.
#[allow(clippy::too_many_arguments)]
fn enter_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: FastTarget,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    instr_pc: u32,
    is_setter: bool,
) -> Option<FastAccessor> {
    match target {
        FastTarget::None => None,
        FastTarget::Js(target) => Some(FastAccessor::Resume(push_accessor(
            vm,
            &target,
            object,
            argument,
            dest,
            instr_pc + 1,
        ))),
        FastTarget::Native(index) => Some(FastAccessor::Done(call_native_target(
            vm, host, index, object, argument, instr_pc, is_setter,
        ))),
    }
}

/// Same as `enter_target`, for the monomorphic fast path that already holds its register base.
#[allow(clippy::too_many_arguments)]
fn enter_target_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: FastTarget,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    instr_pc: u32,
    is_setter: bool,
) -> Option<FastAccessor> {
    match target {
        FastTarget::None => None,
        FastTarget::Js(target) => Some(FastAccessor::Resume(push_accessor_known(
            vm,
            &target,
            object,
            argument,
            dest,
            base,
            instr_pc + 1,
        ))),
        FastTarget::Native(index) => Some(FastAccessor::Done(call_native_target(
            vm, host, index, object, argument, instr_pc, is_setter,
        ))),
    }
}

fn call_native_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    object: Value,
    argument: Option<Value>,
    instr_pc: u32,
    is_setter: bool,
) -> OpResult {
    let mut single = [Value::UNDEFINED; 1];
    let args: &[Value] = match argument {
        Some(value) => {
            single[0] = value;
            &single
        }
        None => &[],
    };
    call_native_accessor(vm, host, index, object, args, instr_pc, is_setter)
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
    let base = vm.register_top();
    push_accessor_known(vm, target, object, argument, dest, base, resume_pc)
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
        caller.pc = resume_pc;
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
    let below = vm.register_top();
    let base = below + NOTE;
    if let Some(caller) = vm.frames.last_mut() {
        caller.reg_end = base as u32;
        caller.pc = resume_pc;
    }
    let place = Place {
        ret_dst: u16::from(dest),
        flags: FRAME_IS_TRAP,
        ..Place::new(base, 3)
    };
    let frame = start::push(vm, &target, place);
    if let Some(saved) = vm.regs[below..].first_chunk_mut::<NOTE>() {
        *saved = [data.target, atom_note(atom), Value::UNDEFINED];
    }
    start::pass(vm, base, data.handler, [data.target, key_value, proxy]);
    Some(Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
#[path = "prop_enter_tests.rs"]
mod tests;
