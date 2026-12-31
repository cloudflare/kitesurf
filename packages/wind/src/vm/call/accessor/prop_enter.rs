// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters cached JS getters, setters, and proxy `get` traps directly inside `run_frames`.
//! Returning `Option<Resume>` avoids leaving the inner interpreter loop and reloading the frame.

use crate::atom::Atom;
use crate::compiler::bytecode::{Entry, IcKind};
use crate::heap::ObjectKind;
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};

use super::super::super::call_cold::is_private_atom;
use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_TRAP, MAX_CALL_DEPTH, NO_RESULT};
use super::super::super::ic::{
    FAST_NATIVE_GETTER, GETTER_SLOTS, OWN_ACCESSOR_PAIR_BIT, PicGetAccessor, PicSetAccessor,
    accessor_target_at, accessor_target_ordinary, fast_native_getter_tag, is_absent_in_shape,
    may_have_accessor, note_getter_miss, pic_accessor_slot, pic_get_accessor, pic_set_accessor,
    place, probe_native_accessor, probe_or_search, probe_ordinary_getter_set, probe_shape_getter,
    proto_accessor, record_accessor, record_proxy_forward_trap, record_shape_getter,
};
use super::super::super::property::atom_key_value;
use super::super::super::{Vm, plain_object};
use super::super::leave::PackedResume;
use super::super::start::{self, Place, Target, find_plain};
use super::super::trap::{NOTE, answers_itself, atom_note};

/// Enters a cached JS getter or proxy `get` trap from `GetPropIc`, returning `None` on any miss
/// so `packed::read_prop_ic` runs safe points, cache fills, native getters, or errors.
#[inline(never)]
pub(crate) fn enter_prop_get_fast(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    obj: Value,
    dest: u16,
    resume_pc: u32,
) -> PackedResume {
    let Some(id) = obj.as_object() else {
        return PackedResume::NONE;
    };
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return PackedResume::NONE;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return PackedResume::NONE;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    let aux = slot_aux as u32;
    if kind != ObjectKind::Ordinary as u64 {
        if kind == ObjectKind::Proxy as u64 {
            let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
            return enter_proxy_get(vm, obj, g1[0] as u32, atom, dest, ic_index, aux, resume_pc);
        }
        return if may_have_accessor(aux) || (aux & 0xFF) == IcKind::OwnAccessor as u32 {
            let (atom, cache_shape) = {
                let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
                (ic.atom, ic.shape)
            };
            enter_prop_other(
                vm,
                atom,
                cache_shape,
                slot_aux,
                id,
                obj,
                None,
                dest,
                resume_pc,
            )
        } else {
            PackedResume::NONE
        };
    }
    let shape = word0 as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let slot = if (aux & 0xFF) == IcKind::OwnAccessor as u32 {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return PackedResume::NONE;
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
            return PackedResume::NONE;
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
            None => return PackedResume::NONE,
        }
    } else {
        return if aux & 0xFF == IcKind::Megamorphic as u32 && aux > 0xFF {
            let (atom, cache_shape) = {
                let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
                (ic.atom, ic.shape)
            };
            enter_prop_other(
                vm,
                atom,
                cache_shape,
                slot_aux,
                id,
                obj,
                None,
                dest,
                resume_pc,
            )
        } else {
            PackedResume::NONE
        };
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_end() as usize;
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return PackedResume::NONE;
    }
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    let Some(target) = accessor_target_ordinary(vm, word0, id, atom, slot, false) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return PackedResume::NONE;
    };
    PackedResume::some(push_accessor_known_at(
        vm, &target, obj, None, dest, base, depth, resume_pc,
    ))
}

/// Enters a cached JS setter from `SetPropIc`, returning `None` on any miss or global target
/// so `packed::set_prop_ic` handles safe points, definitions, strict errors, and cache fills.
#[inline(never)]
pub(crate) fn enter_prop_set_fast(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    target_val: Value,
    value: Value,
    resume_pc: u32,
) -> PackedResume {
    let Some(id) = target_val.as_object() else {
        return PackedResume::NONE;
    };
    if vm.global_object == Some(id) {
        return PackedResume::NONE;
    }
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return PackedResume::NONE;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return PackedResume::NONE;
    };
    let word0 = g0[0];
    let kind = (g1[1] >> 16) & 0xFF;
    let aux = slot_aux as u32;
    if kind != ObjectKind::Ordinary as u64 {
        if kind == ObjectKind::Proxy as u64 {
            let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
            return enter_proxy_set(vm, target_val, g1[0] as u32, atom, value, resume_pc);
        }
        return if may_have_accessor(aux) || (aux & 0xFF) == IcKind::OwnAccessor as u32 {
            let (atom, cache_shape) = {
                let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
                (ic.atom, ic.shape)
            };
            enter_prop_other(
                vm,
                atom,
                cache_shape,
                slot_aux,
                id,
                target_val,
                Some(value),
                NO_RESULT,
                resume_pc,
            )
        } else {
            PackedResume::NONE
        };
    }
    if !may_have_accessor(aux) && (aux & 0xFF) != IcKind::OwnAccessor as u32 {
        return PackedResume::NONE;
    }
    let shape = word0 as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    if aux == (IcKind::OwnAccessor as u32 | OWN_ACCESSOR_PAIR_BIT) {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return PackedResume::NONE;
        }
        return enter_own_shape_setter(vm, id, target_val, value, slot_or_pic, resume_pc);
    }
    let slot = if (aux & 0xFF) == IcKind::Accessor as u32 {
        if shape != crate::vm::dispatch_cold::active_ic(vm, ic_index).shape.0 {
            return PackedResume::NONE;
        }
        slot_or_pic
    } else if aux == IcKind::Polymorphic as u32 {
        match pic_set_accessor(vm, slot_or_pic, ShapeId(shape)) {
            Some(PicSetAccessor::OwnPairSlot(slot)) => {
                return enter_own_shape_setter(vm, id, target_val, value, slot, resume_pc);
            }
            Some(PicSetAccessor::ProtoSlot(slot)) => slot,
            None => return PackedResume::NONE,
        }
    } else {
        return if aux > 0xFF {
            let (atom, cache_shape) = {
                let ic = crate::vm::dispatch_cold::active_ic(vm, ic_index);
                (ic.atom, ic.shape)
            };
            enter_prop_other(
                vm,
                atom,
                cache_shape,
                slot_aux,
                id,
                target_val,
                Some(value),
                NO_RESULT,
                resume_pc,
            )
        } else {
            PackedResume::NONE
        };
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_end() as usize;
    if slot >= GETTER_SLOTS && shape != ShapeId::DICT.0 {
        return PackedResume::NONE;
    }
    let atom = crate::vm::dispatch_cold::active_ic(vm, ic_index).atom;
    let Some(target) = accessor_target_ordinary(vm, word0, id, atom, slot, true) else {
        if slot < GETTER_SLOTS {
            note_getter_miss(vm);
        }
        return PackedResume::NONE;
    };
    PackedResume::some(push_accessor_known(
        vm,
        &target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        resume_pc,
    ))
}

#[allow(clippy::too_many_arguments)]
fn enter_prop_other(
    vm: &mut Vm,
    atom: Atom,
    cache_shape: ShapeId,
    slot_aux: u64,
    id: ObjectId,
    obj: Value,
    argument: Option<Value>,
    dest: u16,
    resume_pc: u32,
) -> PackedResume {
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_end() as usize;
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return PackedResume::NONE;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return PackedResume::NONE;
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
        return PackedResume::NONE;
    }
    if kind_raw == ObjectKind::Ordinary as u64
        && let Some(target) = probe_ordinary_accessor(vm, id, word0, shape, atom, is_setter, true)
    {
        return PackedResume::some(push_accessor_known(
            vm, &target, obj, argument, dest, base, resume_pc,
        ));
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
) -> PackedResume {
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
            return PackedResume::NONE;
        };
        return PackedResume::some(push_accessor_known(
            vm, &target, obj, argument, dest, base, resume_pc,
        ));
    }
    if kind == IcKind::Polymorphic as u32 {
        let Some(slot) = pic_accessor_slot(vm, slot_or_pic, shape) else {
            return PackedResume::NONE;
        };
        let Some(target) = accessor_target_at(vm, vm.heap.header(id), id, atom, slot, is_setter)
        else {
            if slot < GETTER_SLOTS {
                note_getter_miss(vm);
            }
            return PackedResume::NONE;
        };
        return PackedResume::some(push_accessor_known(
            vm, &target, obj, argument, dest, base, resume_pc,
        ));
    }
    PackedResume::NONE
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
) -> PackedResume {
    let is_setter = argument.is_some();
    let Some(target) = resolve_accessor_miss(vm, id, atom, is_setter) else {
        return PackedResume::NONE;
    };
    PackedResume::some(push_accessor_known(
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
fn resolve_accessor_miss(vm: &mut Vm, id: ObjectId, atom: Atom, is_setter: bool) -> Option<Target> {
    let found = proto_accessor(vm, id, atom, true)
        .filter(|acc| acc.getter.to_bits() != acc.setter.to_bits())?;
    let func = if is_setter {
        found.setter
    } else {
        found.getter
    };
    let target = find_plain(vm, func.as_object()?)?;
    let _ = record_accessor(vm, id, atom, target, is_setter);
    Some(target)
}

/// Probes text_places or dense storage directly for Reflect.get before atom interning.
/// Keeps ordinary property and dense index reads off the general atom lookup path.
#[inline(always)]
fn reflect_get_fast(vm: &Vm, id: ObjectId, text: StringId) -> Option<Value> {
    let base = (id.raw() as usize) << 1;
    let flat = vm.heap.cells.as_flattened();
    let &[w0, w1, _, w3] = flat.get(base..).and_then(|s| s.first_chunk::<4>())?;
    let shape = ShapeId(w0 as u32);
    let elements = w1 as u32;
    let w3_lo = w3 as u32;
    let kind = ((w3_lo >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Ordinary as u8 && elements == 0 {
        if shape.0 < ShapeId::FIRST_DYNAMIC || shape.0 >= crate::string::MAX_CACHED_SHAPE {
            return None;
        }
        let offset = vm.heap.strings.text_places.find(shape, text)?;
        let inline_cap = (w3_lo >> 24) as u16;
        let value = if offset < inline_cap {
            flat.get(base + 4 + usize::from(offset))
                .copied()
                .map_or(Value::EMPTY, Value::from_bits)
        } else {
            vm.heap
                .outside_value(id, u32::from(offset) - u32::from(inline_cap))
                .unwrap_or(Value::EMPTY)
        };
        return (!value.is_empty()).then_some(value);
    }
    if kind == ObjectKind::Array as u8 && shape == ShapeId::DENSE_ARRAY {
        if Some(text) == Atom::LENGTH.static_text() {
            let len =
                ElementsId::from_raw(elements).map_or(0, |elements| vm.heap.elements.len(elements));
            return Some(Value::from_u32(len));
        }
        let index = plain_object::dense_index_of_string(&vm.heap.strings, text)?;
        let elements = ElementsId::from_raw(elements)?;
        let value = vm.heap.elements.get_elem(elements, index)?;
        return (!value.is_empty()).then_some(value);
    }
    None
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
    let text = second.as_string();
    if let Some(text) = text
        && let Some(value) = reflect_get_fast(vm, id, text)
    {
        return value.to_bits();
    }
    let atom = match second.as_symbol() {
        Some(symbol) => Atom::from_symbol(symbol),
        None => match text {
            Some(text) => super::super::super::ops::string_to_atom(vm, text),
            None => return Value::EMPTY.to_bits(),
        },
    };
    if let Some(value) = plain_object::read_cached(vm, id, atom) {
        if let Some(text) = text {
            let header = vm.heap.header(id);
            if header.kind == ObjectKind::Ordinary
                && header.elements.is_none()
                && header.shape.0 >= ShapeId::FIRST_DYNAMIC
                && header.shape.0 < crate::string::MAX_CACHED_SHAPE
                && let Some(slot) = place(vm, header.shape, atom)
                && !slot.flags.is_accessor()
            {
                vm.heap
                    .strings
                    .text_places
                    .insert(header.shape, text, slot.offset);
            }
        }
        return value.to_bits();
    }
    if let Some(value) = reflect_get_collection(vm, id, atom, window, argc, first) {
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

/// Fast-paths `Reflect.get` on `Set` and `Map` targets, including cached `.size` getters.
/// Avoids the general Reflect builtin and `get_on_object_with` on reactive collections.
#[inline(never)]
fn reflect_get_collection(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    window: usize,
    argc: u8,
    first: Value,
) -> Option<Value> {
    if is_private_atom(atom) {
        return None;
    }
    let header = vm.heap.header(id);
    if (header.kind != ObjectKind::Set && header.kind != ObjectKind::Map)
        || header.elements.is_some()
        || (header.shape != ShapeId::EMPTY && !header.shape.is_dynamic())
    {
        return None;
    }
    if header.shape.is_dynamic()
        && let Some(slot) = place(vm, header.shape, atom)
    {
        if slot.flags.is_accessor() {
            return None;
        }
        let val = super::super::super::property::read_own_slot(vm, id, header, slot.offset);
        return (!val.is_empty()).then_some(val);
    }
    let Some(proto) = header.proto else {
        return Some(Value::UNDEFINED);
    };
    let found = probe_or_search(vm, proto, atom);
    if !found.is_empty() {
        return Some(found);
    }
    let receiver = if argc >= 3 {
        vm.regs.get(window + 4).copied().unwrap_or(Value::UNDEFINED)
    } else {
        first
    };
    let recv_id = receiver.as_object()?;
    let native = probe_native_accessor(vm, proto, atom).or_else(|| {
        fast_native_getter_tag(vm, proto, atom)?;
        probe_native_accessor(vm, proto, atom)
    })?;
    let val = super::super::run_fast_getter(vm, native.magic, recv_id);
    (!val.is_empty()).then_some(val)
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

#[inline(never)]
fn enter_own_shape_getter(
    vm: &mut Vm,
    id: ObjectId,
    obj: Value,
    offset: u32,
    is_pair: bool,
    dest: u16,
    resume_pc: u32,
) -> PackedResume {
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return PackedResume::NONE;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return PackedResume::NONE;
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_end() as usize;
    let raw = read_shape_slot_fast(vm, cells, g0[1], g1[1], offset);
    let getter = if is_pair {
        let Some(pair) = raw.as_object() else {
            return PackedResume::NONE;
        };
        let payload = vm
            .heap
            .cells
            .get(pair.raw() as usize + 1)
            .map_or(0, |cell| cell[0]);
        let get_raw = payload as u32;
        if get_raw == 0 || get_raw == (payload >> 32) as u32 {
            return PackedResume::NONE;
        }
        let Some(getter_id) = ObjectId::from_raw(get_raw) else {
            return PackedResume::NONE;
        };
        Value::from_object(getter_id)
    } else {
        raw
    };
    let target = match probe_shape_getter(vm, getter) {
        Some(target) => target,
        None => {
            let Some(callee) = getter.as_object() else {
                return PackedResume::NONE;
            };
            let Some(target) = find_plain(vm, callee) else {
                return PackedResume::NONE;
            };
            record_shape_getter(vm, getter, target);
            target
        }
    };
    PackedResume::some(push_accessor_known_at(
        vm, &target, obj, None, dest, base, depth, resume_pc,
    ))
}

#[inline(never)]
fn enter_own_shape_setter(
    vm: &mut Vm,
    id: ObjectId,
    target_val: Value,
    value: Value,
    slot: u32,
    resume_pc: u32,
) -> PackedResume {
    let Some(cells) = vm.heap.cells.get(id.raw() as usize..) else {
        return PackedResume::NONE;
    };
    let Some(&[g0, g1]) = cells.first_chunk::<2>() else {
        return PackedResume::NONE;
    };
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let base = caller.reg_end() as usize;
    let raw = read_shape_slot_fast(vm, cells, g0[1], g1[1], slot);
    let Some(pair) = raw.as_object() else {
        return PackedResume::NONE;
    };
    let payload = vm
        .heap
        .cells
        .get(pair.raw() as usize + 1)
        .map_or(0, |cell| cell[0]);
    let set_raw = (payload >> 32) as u32;
    if set_raw == 0 || set_raw == payload as u32 {
        return PackedResume::NONE;
    }
    let Some(setter_id) = ObjectId::from_raw(set_raw) else {
        return PackedResume::NONE;
    };
    let setter = Value::from_object(setter_id);
    let target = match probe_shape_getter(vm, setter) {
        Some(target) => target,
        None => {
            let Some(callee) = setter.as_object() else {
                return PackedResume::NONE;
            };
            let Some(target) = find_plain(vm, callee) else {
                return PackedResume::NONE;
            };
            record_shape_getter(vm, setter, target);
            target
        }
    };
    PackedResume::some(push_accessor_known_at(
        vm,
        &target,
        target_val,
        Some(value),
        NO_RESULT,
        base,
        depth,
        resume_pc,
    ))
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
    push_accessor_known_at(
        vm,
        target,
        object,
        argument,
        dest,
        base,
        vm.frames.len(),
        resume_pc,
    )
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

/// Installs a `TypedLength` IC entry for `ShapeId::PROXY` on forwarding or trap-less reads.
/// Keeps `CallMethodIc` and already-populated sites untouched so only plain `GetPropIc` warms.
#[cold]
#[inline(never)]
fn warm_proxy_forward_ic(vm: &mut Vm, ic_index: u8, atom: Atom) {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk()) else {
        return;
    };
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_verified_mut())
    {
        body.store_ic(
            usize::from(ic_index),
            crate::compiler::bytecode::InlineCache::with_fields(
                atom,
                ShapeId::PROXY,
                0,
                (IcKind::TypedLength as u32) | (FAST_NATIVE_GETTER << 8),
            ),
        );
    }
}

/// Warms a plain `GetPropIc` site when a non-capturing trap matches `(t, k) => t[k]`.
/// Kept cold so capturing traps never touch `ProtoCache::getters` on the hot proxy path.
#[cold]
#[inline(never)]
fn maybe_warm_proxy_forward(vm: &mut Vm, ic_index: u8, atom: Atom, trap: Value, target: Target) {
    if record_proxy_forward_trap(vm, trap, target) {
        warm_proxy_forward_ic(vm, ic_index, atom);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_proxy_get(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    dest: u16,
    ic_index: u8,
    aux: u32,
    resume_pc: u32,
) -> PackedResume {
    if is_private_atom(atom) {
        return PackedResume::NONE;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let below = caller.reg_end() as usize;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return PackedResume::NONE;
    };
    if data.revoked || !answers_itself(vm, data.target) {
        return PackedResume::NONE;
    }
    let Some(trap_opt) = plain_object::read_get_trap(vm, payload, data) else {
        return PackedResume::NONE;
    };
    let Some(trap) = trap_opt else {
        if dest < crate::vm::frame::METHOD_GET_DST && aux == IcKind::Uninitialized as u32 {
            warm_proxy_forward_ic(vm, ic_index, atom);
        }
        return PackedResume::NONE;
    };
    let Some(trap_id) = trap.as_object() else {
        return PackedResume::NONE;
    };
    let Some(target) = find_plain(vm, trap_id) else {
        return PackedResume::NONE;
    };
    if dest < crate::vm::frame::METHOD_GET_DST
        && aux == IcKind::Uninitialized as u32
        && !target.entry.has(Entry::CAPTURES)
        && target.entry.registers() <= 4
    {
        maybe_warm_proxy_forward(vm, ic_index, atom, trap, target);
    }
    let key_value = atom_key_value(vm, atom);
    let base = below + NOTE;
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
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
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(never)]
fn enter_proxy_set(
    vm: &mut Vm,
    proxy: Value,
    payload: u32,
    atom: Atom,
    value: Value,
    resume_pc: u32,
) -> PackedResume {
    if is_private_atom(atom) {
        return PackedResume::NONE;
    }
    let limit = vm.heap.call_limit();
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(limit) {
        return PackedResume::NONE;
    }
    let below = caller.reg_end() as usize;
    let Some(&data) = vm.heap.proxies.get_raw(payload) else {
        return PackedResume::NONE;
    };
    if data.revoked || !answers_itself(vm, data.target) {
        return PackedResume::NONE;
    }
    let Some(Some(trap)) = plain_object::read_set_trap(vm, payload, data) else {
        return PackedResume::NONE;
    };
    let Some(trap_id) = trap.as_object() else {
        return PackedResume::NONE;
    };
    let Some(target) = find_plain(vm, trap_id) else {
        return PackedResume::NONE;
    };
    let key_value = atom_key_value(vm, atom);
    let base = below + NOTE;
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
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
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
#[path = "prop_enter_tests.rs"]
mod tests;
