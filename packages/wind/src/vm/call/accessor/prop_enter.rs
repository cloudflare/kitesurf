// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{Entry, IcKind};
use crate::heap::ObjectKind;
use crate::value::{ObjectId, ShapeId, Value};
use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, MAX_CALL_DEPTH, NO_RESULT};
use super::super::super::ic::{
    FastTarget, GETTER_SLOTS, OWN_ACCESSOR_PAIR_BIT, PicGetAccessor, PicSetAccessor,
    accessor_target_at, accessor_target_ordinary, fast_native_index, is_absent_in_shape,
    note_getter_miss, pic_accessor_slot, pic_get_accessor, pic_set_accessor, place,
    probe_ordinary_getter_set, probe_shape_getter, proto_accessor, record_accessor,
    record_native_getter, record_native_setter, record_shape_getter,
};
use super::super::super::property::atom_key_value;
use super::super::super::{Vm, plain_object};
use super::super::leave::{AccessorEnter, PackedResume};
use super::super::start::{self, Place, Target, find_plain};
use super::super::trap::{NOTE, answers_itself, atom_note};
const ACCESSOR_IC_MASK: u32 = (1 << IcKind::Polymorphic as u32)
    | (1 << IcKind::Megamorphic as u32)
    | (1 << IcKind::Accessor as u32)
    | (1 << IcKind::OwnAccessor as u32);

/// Returns whether an IC `aux` word can refer to a cached or polymorphic accessor.
/// Uses one bitmask test so unusual-kind guards never expand into a `br_table`.
#[inline(always)]
fn can_have_accessor(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind <= IcKind::OwnAccessor as u32 && (ACCESSOR_IC_MASK & (1u32 << kind)) != 0
}
/// Enters a cached JS getter or proxy trap, or returns a packed native index for `read_prop_ic`.
/// Returns `MISS` otherwise so the slow path runs safe points, cache fills, or errors.
#[inline(never)]
pub(crate) fn enter_prop_get_fast(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    obj: Value,
    dest: u16,
    resume_pc: u32,
) -> AccessorEnter {
    let Some(id) = obj.as_object() else {
        return AccessorEnter::MISS;
    };
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return AccessorEnter::MISS;
    };
    let Some([g0, g1]) = cells.first_chunk::<2>() else {
        return AccessorEnter::MISS;
    };
    let kind = ((g1[1] >> 16) & 0xFF) as u32;
    let aux = slot_aux as u32;
    if kind != ObjectKind::Ordinary as u32 && kind != ObjectKind::DomNode as u32 {
        if !can_have_accessor(aux) && kind != ObjectKind::Proxy as u32 {
            return AccessorEnter::MISS;
        }
        let meta = u32::from(dest) | (u32::from(ic_index) << 16) | (kind << 24);
        return enter_prop_get_unusual(vm, obj, slot_aux, g1[0] as u32, meta, resume_pc);
    }
    let word0 = g0[0];
    let shape = word0 as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let slot = if (aux & 0xFF) == IcKind::OwnAccessor as u32 {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return AccessorEnter::MISS;
        }
        return enter_own_shape_getter(
            vm,
            id,
            obj,
            slot_or_pic,
            aux & OWN_ACCESSOR_PAIR_BIT != 0,
            dest,
            resume_pc,
        );
    } else if (aux & 0xFF) == IcKind::Accessor as u32 {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return AccessorEnter::MISS;
        }
        slot_or_pic
    } else if aux == IcKind::Polymorphic as u32 {
        match pic_get_accessor(vm, slot_or_pic, ShapeId(shape)) {
            Some(PicGetAccessor::OwnSlot(offset)) => {
                return enter_own_shape_getter(vm, id, obj, offset, false, dest, resume_pc);
            }
            Some(PicGetAccessor::OwnPairSlot(offset)) => {
                return enter_own_shape_getter(vm, id, obj, offset, true, dest, resume_pc);
            }
            Some(PicGetAccessor::ProtoSlot(slot)) => slot,
            None => return AccessorEnter::MISS,
        }
    } else {
        return if aux & 0xFF == IcKind::Megamorphic as u32 && aux > 0xFF {
            enter_prop_other(vm, ic_index, slot_aux, id, obj, None, dest, resume_pc)
        } else {
            AccessorEnter::MISS
        };
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let base = caller.reg_end() as usize;
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return AccessorEnter::MISS;
    }
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    let Some(target) = accessor_target_ordinary(vm, word0, id, atom, slot, false) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return AccessorEnter::MISS;
    };
    enter_target_known(vm, target, obj, None, dest, base, depth, resume_pc, false)
}
/// Enters a cached JS setter or proxy trap, or returns a packed native index for `set_prop_ic`.
/// Returns `MISS` for globals or cache misses so the slow path handles definitions and errors.
#[inline(never)]
pub(crate) fn enter_prop_set_fast(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    target_val: Value,
    value: Value,
    resume_pc: u32,
) -> AccessorEnter {
    let Some(id) = target_val.as_object() else {
        return AccessorEnter::MISS;
    };
    if vm.global_object == Some(id) {
        return AccessorEnter::MISS;
    }
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return AccessorEnter::MISS;
    };
    let Some([g0, g1]) = cells.first_chunk::<2>() else {
        return AccessorEnter::MISS;
    };
    let kind = ((g1[1] >> 16) & 0xFF) as u32;
    let aux = slot_aux as u32;
    if kind != ObjectKind::Ordinary as u32 && kind != ObjectKind::DomNode as u32 {
        if !can_have_accessor(aux) && kind != ObjectKind::Proxy as u32 {
            return AccessorEnter::MISS;
        }
        let payload_meta =
            u64::from(g1[0] as u32) | (u64::from(ic_index) << 32) | (u64::from(kind) << 40);
        return enter_prop_set_unusual(vm, target_val, value, slot_aux, payload_meta, resume_pc);
    }
    if !can_have_accessor(aux) {
        return AccessorEnter::MISS;
    }
    let word0 = g0[0];
    let shape = word0 as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    if aux == (IcKind::OwnAccessor as u32 | OWN_ACCESSOR_PAIR_BIT) {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return AccessorEnter::MISS;
        }
        return enter_own_shape_setter(vm, id, target_val, value, slot_or_pic, resume_pc);
    }
    let slot = if (aux & 0xFF) == IcKind::Accessor as u32 {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return AccessorEnter::MISS;
        }
        slot_or_pic
    } else if aux == IcKind::Polymorphic as u32 {
        match pic_set_accessor(vm, slot_or_pic, ShapeId(shape)) {
            Some(PicSetAccessor::OwnPairSlot(slot)) => {
                return enter_own_shape_setter(vm, id, target_val, value, slot, resume_pc);
            }
            Some(PicSetAccessor::ProtoSlot(slot)) => slot,
            None => return AccessorEnter::MISS,
        }
    } else {
        return if aux > 0xFF {
            enter_prop_other(
                vm,
                ic_index,
                slot_aux,
                id,
                target_val,
                Some(value),
                NO_RESULT,
                resume_pc,
            )
        } else {
            AccessorEnter::MISS
        };
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let base = caller.reg_end() as usize;
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return AccessorEnter::MISS;
    }
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    let Some(target) = accessor_target_ordinary(vm, word0, id, atom, slot, true) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return AccessorEnter::MISS;
    };
    enter_target_known(
        vm,
        target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        depth,
        resume_pc,
        true,
    )
}
/// Dispatches non-ordinary, non-proxy receivers to `enter_prop_other` when the IC can hit.
/// Callers already checked that `slot_aux` can hold an accessor before reaching this helper.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_prop_non_ordinary(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> AccessorEnter {
    let Some(id) = obj.as_object() else {
        return AccessorEnter::MISS;
    };
    enter_prop_other(vm, ic_index, slot_aux, id, obj, argument, dest, resume_pc)
}
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_prop_other(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> AccessorEnter {
    let (atom, cache_shape) = {
        let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
        (ic.atom, ic.shape)
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let base = caller.reg_end() as usize;
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return AccessorEnter::MISS;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return AccessorEnter::MISS;
    };
    let word0 = g0[0];
    let shape = ShapeId(word0 as u32);
    let kind_raw = (g1[1] >> 16) & 0xFF;
    let is_setter = argument.is_some();
    let aux = slot_aux as u32;
    let kind = aux & 0xFF;
    if kind != IcKind::Megamorphic as u32 {
        return enter_non_ordinary_accessor(
            vm,
            atom,
            cache_shape,
            slot_aux,
            id,
            obj,
            argument,
            dest,
            base,
            resume_pc,
        );
    }
    if aux >> 8 == 0 {
        return AccessorEnter::MISS;
    }
    if (kind_raw == ObjectKind::Ordinary as u64 || kind_raw == ObjectKind::DomNode as u64)
        && let Some(target) = probe_ordinary_accessor(vm, id, word0, shape, atom, is_setter, true)
    {
        return enter_target_known(
            vm, target, obj, argument, dest, base, depth, resume_pc, is_setter,
        );
    }
    enter_megamorphic_miss(vm, id, atom, obj, argument, dest, base, resume_pc)
}
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_non_ordinary_accessor(
    vm: &mut Vm,
    atom: Atom,
    cache_shape: ShapeId,
    slot_aux: u64,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
) -> AccessorEnter {
    let shape = vm.heap.shape_of(id);
    let aux = slot_aux as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let kind = aux & 0xFF;
    let is_setter = argument.is_some();
    if vm.heap.kind_of(id) == ObjectKind::Closure
        && atom != Atom::LENGTH
        && atom != Atom::NAME
        && atom != vm.atom_prototype
    {
        if let Some(value) = argument {
            if aux == (IcKind::OwnAccessor as u32 | OWN_ACCESSOR_PAIR_BIT) && shape == cache_shape {
                return enter_own_shape_setter(vm, id, obj, value, slot_or_pic, resume_pc);
            }
            if kind == IcKind::Polymorphic as u32
                && let Some(PicSetAccessor::OwnPairSlot(slot)) =
                    pic_set_accessor(vm, slot_or_pic, shape)
            {
                return enter_own_shape_setter(vm, id, obj, value, slot, resume_pc);
            }
        } else {
            if (aux & 0xFF) == IcKind::OwnAccessor as u32 && shape == cache_shape {
                return enter_own_shape_getter(
                    vm,
                    id,
                    obj,
                    slot_or_pic,
                    aux & OWN_ACCESSOR_PAIR_BIT != 0,
                    dest,
                    resume_pc,
                );
            }
            if kind == IcKind::Polymorphic as u32 {
                match pic_get_accessor(vm, slot_or_pic, shape) {
                    Some(PicGetAccessor::OwnSlot(slot)) => {
                        return enter_own_shape_getter(vm, id, obj, slot, false, dest, resume_pc);
                    }
                    Some(PicGetAccessor::OwnPairSlot(slot)) => {
                        return enter_own_shape_getter(vm, id, obj, slot, true, dest, resume_pc);
                    }
                    _ => {}
                }
            }
        }
    }
    if kind == IcKind::Accessor as u32 && slot_or_pic < GETTER_SLOTS && shape == cache_shape {
        let Some(target) =
            accessor_target_at(vm, vm.heap.header(id), id, atom, slot_or_pic, is_setter)
        else {
            note_getter_miss(vm);
            return AccessorEnter::MISS;
        };
        return enter_target_known(
            vm,
            target,
            obj,
            argument,
            dest,
            base,
            vm.frames.len(),
            resume_pc,
            is_setter,
        );
    }
    if kind == IcKind::Polymorphic as u32 {
        let Some(slot) = pic_accessor_slot(vm, slot_or_pic, shape) else {
            return AccessorEnter::MISS;
        };
        let Some(target) = accessor_target_at(vm, vm.heap.header(id), id, atom, slot, is_setter)
        else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return AccessorEnter::MISS;
        };
        return enter_target_known(
            vm,
            target,
            obj,
            argument,
            dest,
            base,
            vm.frames.len(),
            resume_pc,
            is_setter,
        );
    }
    AccessorEnter::MISS
}
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_megamorphic_miss(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    resume_pc: u32,
) -> AccessorEnter {
    let is_setter = argument.is_some();
    let Some(target) = resolve_accessor_miss(vm, id, atom, is_setter) else {
        return AccessorEnter::MISS;
    };
    enter_target_known(
        vm,
        target,
        obj,
        argument,
        dest,
        base,
        vm.frames.len(),
        resume_pc,
        is_setter,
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
    if shape == ShapeId::DICT || shape == ShapeId::EMPTY {
        return probe_ordinary_getter_set(vm, word0, id, atom, is_setter);
    }
    if !shape.is_dynamic() {
        return None;
    }
    let slot = if use_last_absent && is_absent_in_shape(vm, shape, atom) {
        None
    } else {
        place(vm, shape, atom)
    };
    let Some(slot) = slot else {
        return probe_ordinary_getter_set(vm, word0, id, atom, is_setter);
    };
    if !slot.flags.is_accessor() {
        return None;
    }
    resolve_own_shape_accessor(
        vm,
        id,
        slot.offset,
        slot.flags.is_accessor_pair(),
        is_setter,
    )
    .map(FastTarget::Js)
}
#[cold]
#[inline(never)]
fn resolve_own_shape_accessor(
    vm: &mut Vm,
    id: ObjectId,
    offset: u16,
    is_pair: bool,
    is_setter: bool,
) -> Option<Target> {
    let header = vm.heap.header(id);
    let raw = super::super::super::property::read_own_slot(vm, id, header, offset);
    let getter = if is_pair {
        let pair = raw.as_object()?;
        let payload = vm
            .heap
            .cells
            .get(pair.raw() as usize + 1)
            .map_or(0, |cell| cell[0]);
        let get_raw = payload as u32;
        let set_raw = (payload >> 32) as u32;
        if get_raw == set_raw {
            return None;
        }
        let raw = if is_setter { set_raw } else { get_raw };
        Value::from_object(ObjectId::from_raw(raw)?)
    } else if is_setter {
        return None;
    } else {
        raw
    };
    if let Some(target) = probe_shape_getter(vm, getter) {
        return Some(target);
    }
    let target = find_plain(vm, getter.as_object()?)?;
    record_shape_getter(vm, getter, target);
    Some(target)
}
#[cold]
#[inline(never)]
fn resolve_accessor_miss(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    is_setter: bool,
) -> Option<FastTarget> {
    let (found, _) = proto_accessor(vm, id, atom, true)
        .filter(|(acc, cacheable)| *cacheable && acc.getter.to_bits() != acc.setter.to_bits())?;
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
/// Reads a shaped getter slot from the receiver's cell slice or its overflow buffer.
/// Keeps the inline path to one bounds-checked granule load in the same cache line as `g0`.
#[inline(always)]
fn read_shape_slot_fast(vm: &Vm, cells: &[[u64; 2]], word1: u64, word3: u64, offset: u32) -> Value {
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    if offset < inline_cap {
        let granule = 2 + (offset >> 1) as usize;
        return cells.get(granule).map_or(Value::EMPTY, |pair| {
            Value::from_bits(pair[(offset & 1) as usize])
        });
    }
    read_shape_overflow(vm, word1, offset - inline_cap)
}
#[cold]
#[inline(never)]
fn read_shape_overflow(vm: &Vm, word1: u64, index: u32) -> Value {
    let Some(buffer) = crate::value::OverflowId::from_raw((word1 >> 32) as u32) else {
        return Value::EMPTY;
    };
    vm.heap.outside_value_at(buffer, index)
}
#[cold]
#[inline(never)]
fn enter_own_shape_getter(
    vm: &mut Vm,
    id: ObjectId,
    obj: Value,
    offset: u32,
    is_pair: bool,
    dest: u16,
    resume_pc: u32,
) -> AccessorEnter {
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return AccessorEnter::MISS;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return AccessorEnter::MISS;
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let base = caller.reg_end() as usize;
    let raw = read_shape_slot_fast(vm, cells, g0[1], g1[1], offset);
    let getter = if is_pair {
        let Some(pair) = raw.as_object() else {
            return AccessorEnter::MISS;
        };
        let payload = vm
            .heap
            .cells
            .get(pair.raw() as usize + 1)
            .map_or(0, |cell| cell[0]);
        let get_raw = payload as u32;
        if get_raw == 0 || get_raw == (payload >> 32) as u32 {
            return AccessorEnter::MISS;
        }
        let Some(getter_id) = ObjectId::from_raw(get_raw) else {
            return AccessorEnter::MISS;
        };
        Value::from_object(getter_id)
    } else {
        raw
    };
    let target = match probe_shape_getter(vm, getter) {
        Some(target) => target,
        None => {
            let Some(callee) = getter.as_object() else {
                return AccessorEnter::MISS;
            };
            let Some(target) = find_plain(vm, callee) else {
                return AccessorEnter::MISS;
            };
            record_shape_getter(vm, getter, target);
            target
        }
    };
    AccessorEnter::resume(PackedResume::some(push_accessor_known_at(
        vm, &target, obj, None, dest, base, depth, resume_pc,
    )))
}
#[inline(never)]
fn enter_own_shape_setter(
    vm: &mut Vm,
    id: ObjectId,
    target_val: Value,
    value: Value,
    slot: u32,
    resume_pc: u32,
) -> AccessorEnter {
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return AccessorEnter::MISS;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return AccessorEnter::MISS;
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let base = caller.reg_end() as usize;
    let raw = read_shape_slot_fast(vm, cells, g0[1], g1[1], slot);
    let Some(pair) = raw.as_object() else {
        return AccessorEnter::MISS;
    };
    let payload = vm
        .heap
        .cells
        .get(pair.raw() as usize + 1)
        .map_or(0, |cell| cell[0]);
    let set_raw = (payload >> 32) as u32;
    if set_raw == 0 || set_raw == payload as u32 {
        return AccessorEnter::MISS;
    }
    let Some(setter_id) = ObjectId::from_raw(set_raw) else {
        return AccessorEnter::MISS;
    };
    let setter = Value::from_object(setter_id);
    let target = match probe_shape_getter(vm, setter) {
        Some(target) => target,
        None => {
            let Some(callee) = setter.as_object() else {
                return AccessorEnter::MISS;
            };
            let Some(target) = find_plain(vm, callee) else {
                return AccessorEnter::MISS;
            };
            record_shape_getter(vm, setter, target);
            target
        }
    };
    AccessorEnter::resume(PackedResume::some(push_accessor_known_at(
        vm,
        &target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        depth,
        resume_pc,
    )))
}
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn push_accessor_known_at(
    vm: &mut Vm,
    target: &Target,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    depth: usize,
    resume_pc: u32,
) -> Resume {
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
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
/// Pushes a cached JS accessor frame or returns the native index for `packed::*_prop_ic`.
/// Method reads with a native getter fall back to the miss path instead of calling in-loop.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn enter_target_known(
    vm: &mut Vm,
    target: FastTarget,
    object: Value,
    argument: Option<Value>,
    dest: u16,
    base: usize,
    depth: usize,
    resume_pc: u32,
    is_setter: bool,
) -> AccessorEnter {
    match target {
        FastTarget::Js(target) => AccessorEnter::resume(PackedResume::some(
            push_accessor_known_at(vm, &target, object, argument, dest, base, depth, resume_pc),
        )),
        FastTarget::Native(index) => {
            if !is_setter && dest >= crate::vm::frame::METHOD_GET_DST {
                return AccessorEnter::MISS;
            }
            AccessorEnter::native(index)
        }
    }
}
/// Enters a proxy `get` trap directly, or delegates other non-ordinary receivers off line.
/// Keeping `kind == Proxy` out of `enter_prop_get_fast` avoids a `br_table` on ordinary paths.
#[inline(never)]
fn enter_prop_get_unusual(
    vm: &mut Vm,
    proxy: Value,
    slot_aux: u64,
    payload: u32,
    meta: u32,
    resume_pc: u32,
) -> AccessorEnter {
    let dest = meta as u16;
    let ic_index = (meta >> 16) as u8;
    if (meta >> 24) != ObjectKind::Proxy as u32 {
        return enter_prop_non_ordinary(vm, ic_index, slot_aux, proxy, None, dest, resume_pc);
    }
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    if is_private_atom(atom) {
        return AccessorEnter::MISS;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let below = caller.reg_end() as usize;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return AccessorEnter::MISS;
    };
    if data.revoked || !answers_itself(vm, data.target) {
        return AccessorEnter::MISS;
    }
    let Some(Some(trap)) = plain_object::read_get_trap(vm, payload, data) else {
        return AccessorEnter::MISS;
    };
    let Some(trap_id) = trap.as_object() else {
        return AccessorEnter::MISS;
    };
    let Some(target) = find_plain(vm, trap_id) else {
        return AccessorEnter::MISS;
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
    AccessorEnter::resume(PackedResume::some(Resume::at_code(vm, &frame, target.code)))
}
/// Enters a proxy `set` trap directly, or delegates other non-ordinary receivers off line.
/// Keeping `kind == Proxy` out of `enter_prop_set_fast` avoids a `br_table` on ordinary paths.
#[inline(never)]
fn enter_prop_set_unusual(
    vm: &mut Vm,
    proxy: Value,
    value: Value,
    slot_aux: u64,
    payload_meta: u64,
    resume_pc: u32,
) -> AccessorEnter {
    let ic_index = (payload_meta >> 32) as u8;
    if (payload_meta >> 40) != ObjectKind::Proxy as u64 {
        return enter_prop_non_ordinary(
            vm,
            ic_index,
            slot_aux,
            proxy,
            Some(value),
            NO_RESULT,
            resume_pc,
        );
    }
    let payload = payload_meta as u32;
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    if is_private_atom(atom) {
        return AccessorEnter::MISS;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return AccessorEnter::MISS;
    };
    if depth >= caller.call_depth(limit) {
        return AccessorEnter::MISS;
    }
    let below = caller.reg_end() as usize;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return AccessorEnter::MISS;
    };
    if data.revoked || !answers_itself(vm, data.target) {
        return AccessorEnter::MISS;
    }
    let Some(Some(trap)) = plain_object::read_set_trap(vm, payload, data) else {
        return AccessorEnter::MISS;
    };
    let Some(trap_id) = trap.as_object() else {
        return AccessorEnter::MISS;
    };
    let Some(target) = find_plain(vm, trap_id) else {
        return AccessorEnter::MISS;
    };
    let key_value = atom_key_value(vm, atom);
    let base = below + NOTE;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_reg_end(base as u32);
        caller.set_pc_with_upvals_len(resume_pc, super::super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: NO_RESULT,
        flags: FRAME_IS_TRAP,
        ..Place::new(base, 4)
    };
    let frame = start::push(vm, &target, place);
    if let Some(slots) = vm.regs[below..].first_chunk_mut::<8>() {
        *slots = [
            data.target,
            atom_note(atom),
            value,
            data.handler,
            data.target,
            key_value,
            value,
            proxy,
        ];
    }
    AccessorEnter::resume(PackedResume::some(Resume::at_code(vm, &frame, target.code)))
}
#[cfg(test)]
#[path = "prop_enter_tests.rs"]
mod tests;
