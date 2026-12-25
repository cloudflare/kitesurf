// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{Entry, IcKind, InlineCache};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, MAX_CALL_DEPTH, NO_RESULT};
use super::super::super::ic::{
    FastTarget, GETTER_SLOTS, accessor_target_at, accessor_target_ordinary, fast_native_index,
    is_absent_in_shape, may_have_accessor, note_getter_miss, pic_accessor_slot, place,
    probe_ordinary_getter_set, proto_accessor, record_accessor, record_native_getter,
    record_native_setter,
};
use super::super::super::property::atom_key_value;
use super::super::super::{OpResult, Vm, plain_object};
use super::super::leave::PackedResume;
use super::super::start::{self, Place, Target, find_plain};
use super::super::trap::{NOTE, answers_itself, atom_note};
use super::call_native_accessor;

/// Result of an accessor fast-path attempt.
pub(crate) enum FastAccessor {
    None,
    Resume(PackedResume),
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
    dest: u16,
    resume_pc: u32,
) -> FastAccessor {
    let Some(id) = obj.as_object() else {
        return FastAccessor::None;
    };
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return FastAccessor::None;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return FastAccessor::None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    let slot_aux = cache.slot_aux;
    let aux = slot_aux as u32;
    if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
        if kind == ObjectKind::Proxy as u64 {
            return enter_proxy_get(vm, obj, g1[0] as u32, cache.atom, dest, resume_pc);
        }
        return if may_have_accessor(aux) {
            enter_prop_other(vm, host, cache, id, obj, None, dest, resume_pc)
        } else {
            FastAccessor::None
        };
    }
    let shape = word0 as u32;
    if aux == IcKind::Accessor as u32 {
        if shape != cache.shape.0 {
            return FastAccessor::None;
        }
    } else if aux != IcKind::Polymorphic as u32 {
        return if aux & 0xFF == IcKind::Megamorphic as u32 && aux > 0xFF {
            enter_prop_other(vm, host, cache, id, obj, None, dest, resume_pc)
        } else {
            FastAccessor::None
        };
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastAccessor::None;
    };
    if depth >= caller.call_depth(limit) {
        return FastAccessor::None;
    }
    let base = caller.reg_end() as usize;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let slot = if aux == IcKind::Accessor as u32 {
        slot_or_pic
    } else {
        let Some(slot) = pic_accessor_slot(slot_or_pic, ShapeId(shape)) else {
            return FastAccessor::None;
        };
        slot
    };
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return FastAccessor::None;
    }
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, false) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return FastAccessor::None;
    };
    enter_target_known(vm, host, target, obj, None, dest, base, resume_pc, false)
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
    resume_pc: u32,
) -> FastAccessor {
    let Some(id) = target_val.as_object() else {
        return FastAccessor::None;
    };
    if vm.global_object == Some(id) {
        return FastAccessor::None;
    }
    let slot_aux = cache.slot_aux;
    let aux = slot_aux as u32;
    if !may_have_accessor(aux) {
        return FastAccessor::None;
    }
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return FastAccessor::None;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return FastAccessor::None;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    if kind != ObjectKind::Ordinary as u64 && kind != ObjectKind::DomNode as u64 {
        return enter_prop_other(
            vm,
            host,
            cache,
            id,
            target_val,
            Some(value),
            NO_RESULT,
            resume_pc,
        );
    }
    let shape = word0 as u32;
    if aux == IcKind::Accessor as u32 {
        if shape != cache.shape.0 {
            return FastAccessor::None;
        }
    } else if aux != IcKind::Polymorphic as u32 {
        return if aux > 0xFF {
            enter_prop_other(
                vm,
                host,
                cache,
                id,
                target_val,
                Some(value),
                NO_RESULT,
                resume_pc,
            )
        } else {
            FastAccessor::None
        };
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastAccessor::None;
    };
    if depth >= caller.call_depth(limit) {
        return FastAccessor::None;
    }
    let base = caller.reg_end() as usize;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let slot = if aux == IcKind::Accessor as u32 {
        slot_or_pic
    } else {
        let Some(slot) = pic_accessor_slot(slot_or_pic, ShapeId(shape)) else {
            return FastAccessor::None;
        };
        slot
    };
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return FastAccessor::None;
    }
    let Some(target) = accessor_target_ordinary(vm, word0, id, cache.atom, slot, true) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return FastAccessor::None;
    };
    enter_target_known(
        vm,
        host,
        target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        resume_pc,
        true,
    )
}

fn enter_prop_other(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> FastAccessor {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastAccessor::None;
    };
    if depth >= caller.call_depth(limit) {
        return FastAccessor::None;
    }
    let base = caller.reg_end() as usize;
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return FastAccessor::None;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return FastAccessor::None;
    };
    let word0 = g0[0];
    let shape = ShapeId(word0 as u32);
    let kind_raw = (g1[1] >> 16) & 0xFF;
    let is_setter = argument.is_some();
    let kind = cache.aux() & 0xFF;
    if kind != IcKind::Megamorphic as u32 {
        return enter_non_ordinary_accessor(
            vm, host, cache, id, obj, argument, dest, base, resume_pc,
        );
    }
    if cache.aux_meta() == 0 {
        return FastAccessor::None;
    }
    if (kind_raw == ObjectKind::Ordinary as u64 || kind_raw == ObjectKind::DomNode as u64)
        && let Some(target) =
            probe_ordinary_accessor(vm, id, word0, shape, cache.atom, is_setter, true)
    {
        return enter_target_known(
            vm, host, target, obj, argument, dest, base, resume_pc, is_setter,
        );
    }
    enter_megamorphic_miss(
        vm, host, id, cache.atom, obj, argument, dest, base, resume_pc,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_non_ordinary_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    cache: &InlineCache,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
) -> FastAccessor {
    let shape = vm.heap.shape_of(id);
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
            return FastAccessor::None;
        };
        return enter_target_known(
            vm, host, target, obj, argument, dest, base, resume_pc, is_setter,
        );
    }
    let kind = cache.aux() & 0xFF;
    if kind == IcKind::Polymorphic as u32 {
        let Some(slot) = pic_accessor_slot(cache.slot_or_pic(), shape) else {
            return FastAccessor::None;
        };
        let Some(target) =
            accessor_target_at(vm, vm.heap.header(id), id, cache.atom, slot, is_setter)
        else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return FastAccessor::None;
        };
        return enter_target_known(
            vm, host, target, obj, argument, dest, base, resume_pc, is_setter,
        );
    }
    FastAccessor::None
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_megamorphic_miss(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
) -> FastAccessor {
    let is_setter = argument.is_some();
    let Some(target) = resolve_accessor_miss(vm, id, atom, is_setter) else {
        return FastAccessor::None;
    };
    enter_target_known(
        vm, host, target, obj, argument, dest, base, resume_pc, is_setter,
    )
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
) -> Option<FastTarget> {
    if atom == vm.atom_prototype {
        return None;
    }
    let absent = shape == ShapeId::DICT
        || shape == ShapeId::EMPTY
        || (shape.is_dynamic()
            && if use_last_absent {
                is_absent_in_shape(vm, shape, atom)
            } else {
                place(vm, shape, atom).is_none()
            });
    if absent {
        return probe_ordinary_getter_set(vm, word0, id, atom, is_setter);
    }
    None
}

#[cold]
#[inline(never)]
fn resolve_accessor_miss(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    is_setter: bool,
) -> Option<FastTarget> {
    let found = proto_accessor(vm, id, atom, true)
        .filter(|acc| acc.getter.to_bits() != acc.setter.to_bits())?;
    let func = if is_setter {
        found.setter
    } else {
        found.getter
    };
    let func_id = func.as_object()?;
    if let Some(index) = fast_native_index(vm, func) {
        let _ = if is_setter {
            record_native_setter(vm, id, atom, func_id, index)
        } else {
            record_native_getter(vm, id, atom, func_id, index)
        };
        return Some(FastTarget::Native(index));
    }
    let target = find_plain(vm, func_id)?;
    let _ = record_accessor(vm, id, atom, target, is_setter);
    Some(FastTarget::Js(target))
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
    if !header.kind.is_ordinary_like()
        || (header.elements.is_some()
            && super::super::super::property_cold::atom_index(vm, atom).is_some())
    {
        return false;
    }
    let proto = header.proto.map_or(0, ObjectId::raw);
    let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
    let target = probe_ordinary_accessor(vm, id, word0, header.shape, atom, false, false)
        .or_else(|| resolve_accessor_miss(vm, id, atom, false));
    let Some(FastTarget::Js(target)) = target else {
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

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn enter_target_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: FastTarget,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
    is_setter: bool,
) -> FastAccessor {
    match target {
        FastTarget::None => FastAccessor::None,
        FastTarget::Js(target) => FastAccessor::Resume(PackedResume::some(push_accessor_known(
            vm, &target, object, argument, dest, base, resume_pc,
        ))),
        FastTarget::Native(index) => FastAccessor::Done(call_native_target(
            vm, host, index, object, argument, resume_pc, is_setter,
        )),
    }
}

fn call_native_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    object: Value,
    argument: Option<Value>,
    resume_pc: u32,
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
    call_native_accessor(
        vm,
        host,
        index,
        object,
        args,
        resume_pc.wrapping_sub(1),
        is_setter,
    )
}

#[inline(never)]
fn enter_proxy_get(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    dest: u16,
    resume_pc: u32,
) -> FastAccessor {
    if is_private_atom(atom) {
        return FastAccessor::None;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return FastAccessor::None;
    };
    if depth >= caller.call_depth(limit) {
        return FastAccessor::None;
    }
    let below = caller.reg_end() as usize;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return FastAccessor::None;
    };
    if data.revoked || !answers_itself(vm, data.target) {
        return FastAccessor::None;
    }
    let Some(Some(trap)) = plain_object::read_get_trap(vm, payload, data) else {
        return FastAccessor::None;
    };
    let Some(trap_id) = trap.as_object() else {
        return FastAccessor::None;
    };
    let Some(target) = find_plain(vm, trap_id) else {
        return FastAccessor::None;
    };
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
    FastAccessor::Resume(PackedResume::some(Resume::at_code(vm, &frame, target.code)))
}

#[cfg(test)]
#[path = "prop_enter_tests.rs"]
mod tests;
