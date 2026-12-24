// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::heap::{FLAG_CLEAN, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::value::{ChunkId, ElementsId, ObjectId, OverflowId, ShapeId, Value};

use super::property::{typed_view, write_own_slot};
use super::{OpResult, Vm};

mod index_cache;
mod proto_cache;
#[cfg(test)]
mod addition_tests;
#[cfg(test)]
mod length_tests;
#[cfg(test)]
mod tests;

pub(crate) use index_cache::{inherits_no_index, inherits_no_index_at, inherits_no_index_push};
use proto_cache::Accessor;
pub(crate) use proto_cache::{
    Found, GETTER_SLOTS, ProtoCache, accessor as proto_accessor, accessor_target_at,
    answered_by_kind, describe, find, inherited, lookup, note_getter_miss, place, record_accessor,
    watch,
};
pub(super) use super::ic_cold::{get_elem_by_name, set_elem_by_name};
pub(crate) use super::ic_cold::{get_elem_slow, get_prop_ic, read_prop_ic, set_elem_slow, set_prop_ic};

/// Raw pinned pointers used by the out-of-line cache-hit fast path.
#[derive(Clone, Copy)]
pub(crate) struct RawView {
    pub cells: *mut u64,
    pub pics: *const PicTable,
}

/// Whether a site found a property of the object itself. The cells of two objects with one shape
/// can differ in size, so neither kind says on which side of the end of the cell the value is.
#[inline(always)]
pub(super) fn is_own(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind == IcKind::OwnInline as u32 || kind == IcKind::OwnOverflow as u32
}

/// Whether a site can have found an accessor, so the miss path has to ask for one.
#[inline(always)]
pub(crate) fn may_have_accessor(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind == IcKind::Accessor as u32
        || kind == IcKind::Polymorphic as u32
        || kind == IcKind::Megamorphic as u32
}

/// No property has the value `EMPTY`, so it can stand for `None` when a function returns. An
/// `Option<Value>` does not fit in the one result of a Wasm function and would go through memory.
#[inline(always)]
pub(super) fn answer(value: Value) -> Option<Value> {
    (!value.is_empty()).then_some(value)
}

#[inline(always)]
fn header_word(cells: *mut u64, id: ObjectId, word: u32) -> u64 {
    debug_assert!(word < 4);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the four header words lie inside the object's cell.
    unsafe { *cells.add((view_cell_base(id) + word) as usize) }
}

/// Reads property number `slot` of an object with a shape that has it. `word3` is the last word
/// of its header, which says how many properties are in the cell.
#[inline(always)]
fn own_value(vm: &Vm, cells: *mut u64, id: ObjectId, word3: u64, slot: u32) -> Value {
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    if slot >= inline_cap {
        let Some(buffer) = OverflowId::from_raw((header_word(cells, id, 1) >> 32) as u32) else {
            return Value::EMPTY;
        };
        return vm.heap.outside_value_at(buffer, slot - inline_cap);
    }
    let word_index = view_cell_base(id) + 4 + slot;
    // SAFETY: the shape matched and inline_cap bounds the slot.
    // The object's cell never shrinks while its shape refers to it.
    Value::from_bits(unsafe { *cells.add(word_index as usize) })
}

/// Whether the fast path may write to an object with this last header word. The caches depend on
/// a prototype, and the collector has to hear of the first write to an old object.
#[inline(always)]
fn admits_write(vm: &mut Vm, cells: &mut *mut u64, id: ObjectId, word3: u64) -> bool {
    if word3 & u64::from(FLAG_IS_PROTO | FLAG_CLEAN) == 0 {
        return true;
    }
    if !vm.heap.admit_write(id) {
        return false;
    }
    *cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    true
}

/// Overwrites property number `slot` of an object with a shape that has it. All overwrites of
/// the fast path end here, in the cell or outside, after `admits_write` has allowed them.
#[inline(always)]
fn store_own(
    vm: &mut Vm,
    cells: *mut u64,
    id: ObjectId,
    word3: u64,
    slot: u32,
    value: Value,
) -> bool {
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    if slot >= inline_cap {
        let Some(buffer) = OverflowId::from_raw((header_word(cells, id, 1) >> 32) as u32) else {
            return false;
        };
        return vm.heap.set_outside_at(buffer, slot - inline_cap, value);
    }
    let word_index = view_cell_base(id) + 4 + slot;
    // SAFETY: the shape matched and inline_cap bounds the slot.
    // The object's cell never shrinks while its shape refers to it.
    unsafe { *cells.add(word_index as usize) = value.to_bits() };
    true
}

/// Applies a cached inline PIC property write without re-entering the IC.
#[inline(never)]
pub(crate) fn fast_pic_set(
    vm: &mut Vm,
    cells: *mut u64,
    table: &PicTable,
    atom: Atom,
    id_and_defines: u32,
    value: Value,
) -> bool {
    let defines = id_and_defines >> 31 != 0;
    let Some(id) = ObjectId::from_raw(id_and_defines & 0x7FFF_FFFF) else {
        return false;
    };
    let base = view_cell_base(id);
    let (shape_word, word3) = (header_word(cells, id, 0), header_word(cells, id, 3));
    let mut cells = cells;
    if !admits_write(vm, &mut cells, id, word3) {
        return false;
    }
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    for entry in &table.entries {
        let shape_aux = entry.shape_aux;
        if shape_aux as u32 != shape {
            if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
                break;
            }
            continue;
        }
        let aux = (shape_aux >> 32) as u32;
        match aux & 0xFF {
            kind if is_own(kind) => {
                let slot = entry.slot_or_target & 0x7FFF;
                if (aux >> 8) & 1 != 0 && store_own(vm, cells, id, word3, slot, value) {
                    return true;
                }
            }
            kind if kind == IcKind::TransitionInline as u32 => {
                debug_assert!(super::property_cold::atom_index(vm, atom).is_none());
                if ((word3 >> 16) & 0xFF) as u8 != ObjectKind::Ordinary as u8
                    && !can_transition_raw(vm, word3, atom)
                {
                    return false;
                }
                let offset = aux >> 8;
                if offset > 0xFF || offset >= inline_cap {
                    continue;
                }
                if word3 & u64::from(FLAG_EXTENSIBLE) == 0 {
                    continue;
                }
                if !defines && !may_add(vm, proto, atom) {
                    return false;
                }
                let word_index = base + 4 + offset;
                let next_shape = u64::from(entry.slot_or_target);
                cells = vm.heap.cells.as_mut_ptr() as *mut u64;
                // SAFETY: the shape matched and inline_cap bounds the slot. may_add can move
                // the table, so its address was read again after it.
                unsafe {
                    *cells.add(base as usize) = (shape_word & 0xFFFF_FFFF_0000_0000) | next_shape;
                    *cells.add(word_index as usize) = value.to_bits();
                }
                return true;
            }
            _ => {
                let outside =
                    InlineCache::with_fields(atom, entry.shape(), entry.slot_or_target, aux);
                if set_elsewhere(vm, &outside, id, value, defines) {
                    return true;
                }
            }
        }
    }
    false
}

#[inline(always)]
fn view_cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

#[inline(always)]
fn fast_transition_set(
    vm: &mut Vm,
    cells: *mut u64,
    cache: &InlineCache,
    slot_aux: u64,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let aux = slot_aux as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let offset = aux >> 8;
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    let (word0, word3) = unsafe {
        let word0 = *cells.add(base as usize);
        if (word0 as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *cells.add((base + 3) as usize);
        (word0, word3)
    };
    let flags = word3 & u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO);
    if flags != u64::from(FLAG_EXTENSIBLE) || offset >= ((word3 >> 24) & 0xFF) as u32 {
        return false;
    }
    debug_assert!(super::property_cold::atom_index(vm, cache.atom).is_none());
    if ((word3 >> 16) & 0xFF) as u8 != ObjectKind::Ordinary as u8
        && !can_transition_raw(vm, word3, cache.atom)
    {
        return false;
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    if !defines && !may_add(vm, proto, cache.atom) {
        return false;
    }
    if word3 & u64::from(FLAG_CLEAN) != 0 {
        vm.heap.record_write(id);
    }
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    // SAFETY: the shape and inline capacity were checked above. may_add and record_write
    // can move the table, so its address was read again after both.
    unsafe {
        let next_shape = u64::from(slot_or_pic);
        *cells.add(base as usize) = (word0 & 0xFFFF_FFFF_0000_0000) | next_shape;
        *cells.add(word_index as usize) = value.to_bits();
    }
    true
}

/// Whether a cached shape transition may store `atom` on an object of this kind. Index atoms
/// are refused when transitions are recorded, so ordinary objects need only a kind check.
#[inline(always)]
pub(super) fn can_transition(vm: &Vm, kind: ObjectKind, flags: u16, atom: Atom) -> bool {
    debug_assert!(super::property_cold::atom_index(vm, atom).is_none());
    kind == ObjectKind::Ordinary || can_transition_other(vm, kind, flags, atom)
}

#[inline(always)]
fn can_transition_raw(vm: &Vm, word3: u64, atom: Atom) -> bool {
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    let flags = (word3 as u16) & !FLAG_CLEAN;
    can_transition_other(vm, kind, flags, atom)
}

#[inline(never)]
fn can_transition_other(vm: &Vm, kind: ObjectKind, flags: u16, atom: Atom) -> bool {
    let suited = match kind {
        ObjectKind::Array => atom != Atom::LENGTH,
        ObjectKind::Closure | ObjectKind::NativeFn => true,
        _ => false,
    };
    suited && !super::upvalue::creates_on_first_use_flags(vm, kind, flags, atom)
}

#[inline]
pub(super) fn may_add(vm: &mut Vm, proto: Option<ObjectId>, atom: crate::atom::Atom) -> bool {
    match proto {
        Some(proto) => proto_cache::inherited_allows_addition(vm, proto, atom),
        None => true,
    }
}

#[inline(always)]
pub(super) fn fast_set_prop(
    vm: &mut Vm,
    view: RawView,
    cache: &InlineCache,
    target: Value,
    value: Value,
    defines: bool,
) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let slot_aux = cache.slot_aux;
    let aux = slot_aux as u32;
    let kind = aux & 0xFF;
    if is_own(aux) {
        fast_own_set(vm, view.cells, cache, slot_aux, id, value)
    } else if kind == IcKind::TransitionInline as u32 {
        fast_transition_set(vm, view.cells, cache, slot_aux, id, value, defines)
    } else if kind == IcKind::Polymorphic as u32 {
        let slot_or_pic = (slot_aux >> 32) as u32;
        // SAFETY: slot_or_pic < pics.len per verify_chunk and alloc_pic ordering.
        // The active frame pins the chunk body while its PIC table stays resident.
        let table = unsafe { &*view.pics.add(slot_or_pic as usize) };
        debug_assert!(id.raw() < (1 << 31));
        let id_and_defines = id.raw() | (u32::from(defines) << 31);
        fast_pic_set(vm, view.cells, table, cache.atom, id_and_defines, value)
    } else {
        set_elsewhere(vm, cache, id, value, defines)
    }
}

/// Adds a property outside the cell of its object, or overwrites one by name. One call for both
/// keeps the main loop small, which contains the function that calls this one.
#[inline(never)]
fn set_elsewhere(
    vm: &mut Vm,
    cache: &InlineCache,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let kind = cache.aux() & 0xFF;
    if kind == IcKind::TransitionOverflow as u32 {
        add_outside(vm, cache, id, value, defines)
    } else if kind == IcKind::Dictionary as u32 {
        !defines && overwrite_dictionary(vm, id, cache.atom, value)
    } else {
        // Only a site for a name that no kind of object treats differently has this bit.
        // A definition can also change what kind of property it is, so it stays out.
        let named = kind == IcKind::Megamorphic as u32 && cache.aux_meta() != 0;
        named && !defines && overwrite_by_name(vm, id, cache.atom, value)
    }
}

/// The new shape is stored last, when the value is already in its place. Objects whose kind
/// has rules of its own for new properties are left to the slow path.
fn add_outside(
    vm: &mut Vm,
    cache: &InlineCache,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let header = vm.heap.header(id);
    let checked = FLAG_EXTENSIBLE | FLAG_IS_PROTO;
    let plain =
        header.kind == ObjectKind::Ordinary || (header.kind == ObjectKind::Array && !defines);
    if header.shape != cache.shape || header.flags & checked != FLAG_EXTENSIBLE || !plain {
        return false;
    }
    if !defines && !may_add(vm, header.proto, cache.atom) {
        return false;
    }
    if write_own_slot(vm, id, cache.aux_meta() as u16, value).is_err() {
        return false;
    }
    vm.heap.set_shape(id, ShapeId(cache.slot_or_pic()));
    true
}

/// Overwrites a writable data property of an ordinary dictionary. A prototype keeps its slow
/// path on a changed value so the epoch bumps, and the global object must sync its binding.
fn overwrite_dictionary(vm: &mut Vm, id: ObjectId, atom: crate::atom::Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || vm.global_object == Some(id)
    {
        return false;
    }
    if header.elements.is_some() && super::property_cold::atom_index(vm, atom).is_some() {
        return false;
    }
    let dicts = &mut vm.heap.dicts;
    let Some(place) = dicts
        .get_raw(header.aux)
        .and_then(|dict| dict.position(atom))
    else {
        return false;
    };
    if header.flags & FLAG_IS_PROTO != 0 {
        return dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.slots().get(place))
            .is_some_and(|entry| {
                entry.atom == atom
                    && !entry.flags.is_accessor()
                    && entry.flags.is_writable()
                    && entry.value.to_bits() == value.to_bits()
            });
    }
    let Some(mut dict) = dicts.get_raw_mut_storing_at(header.aux, place, value) else {
        return false;
    };
    let Some(entry) = dict.entry_mut(place) else {
        return false;
    };
    if entry.atom != atom || entry.flags.is_accessor() || !entry.flags.is_writable() {
        return false;
    }
    entry.value = value;
    true
}

/// Overwrites an ordinary property at a site that has met too many shapes to remember them.
/// An assignment to the global object also has to reach the binding of that name.
fn overwrite_by_name(vm: &mut Vm, id: ObjectId, atom: crate::atom::Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.flags & FLAG_IS_PROTO != 0
        || vm.global_object == Some(id)
    {
        return false;
    }
    match place(vm, header.shape, atom) {
        Some(slot) if slot.flags.is_writable() && !slot.flags.is_accessor() => {
            write_own_slot(vm, id, slot.offset, value).is_ok()
        }
        _ => false,
    }
}

#[inline(always)]
fn fast_own_set(
    vm: &mut Vm,
    cells: *mut u64,
    cache: &InlineCache,
    slot_aux: u64,
    id: ObjectId,
    value: Value,
) -> bool {
    let aux = slot_aux as u32;
    if aux & (1 << 8) == 0 || header_word(cells, id, 0) as u32 != cache.shape.0 {
        return false;
    }
    let (word3, slot) = (
        header_word(cells, id, 3),
        ((slot_aux >> 32) as u32) & 0x7FFF,
    );
    let mut cells = cells;
    admits_write(vm, &mut cells, id, word3) && store_own(vm, cells, id, word3, slot, value)
}

/// Reads a property that the site found in the object itself. Large objects keep most of their
/// state outside their cell, which costs three more loads here and no call.
#[inline(always)]
fn view_own_id(vm: &Vm, cells: *mut u64, shape: ShapeId, slot_aux: u64, id: ObjectId) -> Value {
    if header_word(cells, id, 0) as u32 != shape.0 {
        return Value::EMPTY;
    }
    let slot = ((slot_aux >> 32) as u32) & 0x7FFF;
    own_value(vm, cells, id, header_word(cells, id, 3), slot)
}

#[inline(always)]
pub(super) fn view_own(
    vm: &Vm,
    cells: *mut u64,
    shape: ShapeId,
    slot_aux: u64,
    obj: Value,
) -> Value {
    let Some(id) = obj.as_object() else {
        return Value::EMPTY;
    };
    view_own_id(vm, cells, shape, slot_aux, id)
}

#[inline(never)]
fn view_array_length(cells: *mut u64, vm: &Vm, cache: &InlineCache, id: ObjectId) -> Value {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    unsafe {
        let shape_word = *cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 || cache.shape == ShapeId::DICT {
            return Value::EMPTY;
        }
        let word3 = *cells.add((base + 3) as usize);
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
            return Value::EMPTY;
        }
        let word1 = *cells.add((base + 1) as usize);
        let length = match ElementsId::from_raw(word1 as u32) {
            Some(elements) => vm.heap.elements.len(elements),
            None => 0,
        };
        Value::from_u32(length)
    }
}

/// Reads a property of a dictionary object. `EMPTY` leaves the read to the general path.
#[inline(never)]
fn view_dictionary(vm: &mut Vm, cells: *mut u64, atom: Atom, id: ObjectId) -> Value {
    let base = view_cell_base(id);
    // SAFETY: same as header_word: the cell never shrinks.
    let (word0, word1) = unsafe { (*cells.add(base as usize), *cells.add(base as usize + 1)) };
    if word0 as u32 != ShapeId::DICT.0 {
        return Value::EMPTY;
    }
    let Some(dict) = vm.heap.dicts.get_raw((word1 >> 32) as u32) else {
        return Value::EMPTY;
    };
    if let Some(entry) = dict.get(atom) {
        if entry.flags.is_accessor() || entry.value.is_empty() {
            return Value::EMPTY;
        }
        return entry.value;
    }
    // A closure or boxed string creates some names on first use; the general path does that.
    if super::upvalue::creates_on_first_use(vm, vm.heap.header(id), atom) {
        return Value::EMPTY;
    }
    // Not own: the shared table answers for the chain above, as `find_by_name` does.
    match ObjectId::from_raw((word0 >> 32) as u32) {
        Some(start) => proto_cache::inherited(vm, start, atom),
        None => Value::UNDEFINED,
    }
}

/// Every typed array has its length in its view when its lookup reaches the original getter.
/// Callers have checked its shape, which would show a property of that name.
#[inline(never)]
fn typed_length_slow(vm: &Vm, id: ObjectId, proto: Option<ObjectId>) -> Value {
    let Some(view) = typed_view(vm, id) else {
        return Value::EMPTY;
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW || !proto_cache::typed_length_valid(vm, proto) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let oob = header.flags & crate::builtins::typed_array::view::VIEW_OOB != 0;
    let detached = view.buffer.is_some_and(|buffer| {
        vm.heap.kind_of(buffer) == ObjectKind::ArrayBuffer
            && vm
                .heap
                .array_buffers
                .get_raw(vm.heap.header(buffer).payload as u32)
                .is_some_and(|data| data.is_detached())
    });
    if oob || detached {
        Value::ZERO
    } else {
        Value::from_u32(view.length)
    }
}

/// Whether `id` inherits `length` from the original getter on `%TypedArray%.prototype`.
/// Any own property before that object, or a replacement getter, keeps the fast path away.
pub(super) fn typed_length_fill(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(ta_proto) = vm.intrinsics.typed_array_proto else {
        return false;
    };
    let Some(original) = vm.intrinsics.typed_array_length_getter else {
        return false;
    };
    let Some(start) = vm.heap.header(id).proto else {
        return false;
    };
    let mut current = start;
    loop {
        let header = vm.heap.header(current);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return false;
        }
        let own = crate::vm::property::own_private(vm, current, Atom::LENGTH);
        if current == ta_proto {
            let valid = own.is_some_and(|(flags, getter, _)| {
                flags.is_accessor() && getter.as_object() == Some(original)
            });
            if valid {
                proto_cache::remember_typed_length(vm, start, ta_proto);
            }
            return valid;
        }
        if own.is_some() {
            return false;
        }
        let Some(next) = header.proto else {
            return false;
        };
        current = next;
    }
}

/// Checks whether `(proto, atom)` currently caches a stateless getter with a direct shortcut.
/// `describe` has already watched the prototype chain, so epoch checks keep the site sound.
pub(super) fn fast_native_getter_ready(vm: &Vm, proto: ObjectId, atom: Atom) -> bool {
    proto_cache::probe_getter(vm, proto, atom)
        .and_then(Value::as_object)
        .is_some_and(|callee| super::call::is_fast_getter(vm, callee))
}

#[inline(always)]
fn fast_native_getter(vm: &Vm, id: ObjectId, proto: Option<ObjectId>, atom: Atom) -> Value {
    let Some(proto) = proto else {
        return Value::EMPTY;
    };
    let Some(callee) = proto_cache::probe_getter(vm, proto, atom).and_then(Value::as_object) else {
        return Value::EMPTY;
    };
    super::call::run_fast_getter(vm, callee, id)
}

#[inline(always)]
fn read_typed_length_inline(
    vm: &Vm,
    cells: *mut u64,
    aux: u32,
    atom: Atom,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> Value {
    if aux >> 8 != 0 {
        return fast_native_getter(vm, id, proto, atom);
    }
    let word3 = header_word(cells, id, 3);
    if ((word3 >> 16) & 0xFF) == ObjectKind::TypedArray as u64 {
        let payload = header_word(cells, id, 2);
        if (payload >> 32) != 0 && proto_cache::typed_length_valid(vm, proto) {
            return Value::from_u32((word3 >> 32) as u32);
        }
        return typed_length_slow(vm, id, proto);
    }
    let header = vm.heap.header(id);
    super::upvalue::unasked_length(vm, header).unwrap_or(Value::EMPTY)
}

#[inline(never)]
fn pic_typed_length(vm: &Vm, cells: *mut u64, aux: u32, atom: Atom, id: ObjectId) -> Value {
    let proto = ObjectId::from_raw((header_word(cells, id, 0) >> 32) as u32);
    read_typed_length_inline(vm, cells, aux, atom, id, proto)
}

/// Reads what the cell of the object says little about. One call for all of these keeps the
/// main loop small. It gets the parts of the cache, which as a whole would go through memory.
#[inline(never)]
fn view_elsewhere(
    vm: &mut Vm,
    cells: *mut u64,
    cache: &InlineCache,
    aux: u32,
    id: ObjectId,
) -> Value {
    let kind = aux & 0xFF;
    if kind == IcKind::TypedLength as u32 {
        let word0 = header_word(cells, id, 0);
        if word0 as u32 != cache.shape.0 {
            return Value::EMPTY;
        }
        let proto = ObjectId::from_raw((word0 >> 32) as u32);
        return read_typed_length_inline(vm, cells, aux, cache.atom, id, proto);
    }
    if kind == IcKind::Megamorphic as u32 && aux >> 8 != 0 {
        proto_cache::find_by_name(vm, id, cache.atom)
    } else {
        Value::EMPTY
    }
}

/// While the first prototype keeps the shape the site saw, the slot holds the current value,
/// so that needs neither an epoch nor a mark that would slow writes to the prototype.
#[inline(always)]
fn view_proto_get(
    cells: *mut u64,
    vm: &mut Vm,
    cache: &InlineCache,
    slot_aux: u64,
    id: ObjectId,
) -> Value {
    let shape_word = header_word(cells, id, 0);
    if (shape_word as u32) != cache.shape.0 {
        return Value::EMPTY;
    }
    let Some(start) = ObjectId::from_raw((shape_word >> 32) as u32) else {
        return Value::EMPTY;
    };
    if header_word(cells, start, 0) as u32 == (slot_aux >> 32) as u32 {
        let word3 = header_word(cells, start, 3);
        return own_value(vm, cells, start, word3, (slot_aux as u32) >> 8);
    }
    proto_cache::inherited(vm, start, cache.atom)
}

/// Checks the first two PIC slots for an own property without a loop or stack check.
/// Non-own entries and slots beyond the first two fall back to `view_pic_rest`.
#[inline(always)]
fn view_pic_get(
    view: RawView,
    vm: &mut Vm,
    cache: &InlineCache,
    table_index: u32,
    id: ObjectId,
) -> Value {
    let shape = header_word(view.cells, id, 0) as u32;
    // SAFETY: table_index < pics.len per verify_chunk and alloc_pic ordering.
    // The active frame pins the chunk body while its PIC table stays resident.
    let table = unsafe { &*view.pics.add(table_index as usize) };
    let e0 = table.entries[0].shape_aux;
    let (entry, shape_aux) = if e0 as u32 == shape {
        (&table.entries[0], e0)
    } else {
        let e1 = table.entries[1].shape_aux;
        if e1 as u32 == shape {
            (&table.entries[1], e1)
        } else if e1 == PicEntry::EMPTY_SHAPE_AUX {
            return Value::EMPTY;
        } else {
            return view_pic_rest(vm, view.cells, table, cache.atom, id);
        }
    };
    if is_own((shape_aux >> 32) as u32) {
        let word3 = header_word(view.cells, id, 3);
        let value = own_value(vm, view.cells, id, word3, entry.slot_or_target & 0x7FFF);
        if !value.is_empty() {
            return value;
        }
    }
    view_pic_rest(vm, view.cells, table, cache.atom, id)
}

/// Scans all PIC slots for entries beyond the first two or non-own cache kinds.
/// Keeping the loop out of line avoids V8 loop stack checks and spills in `run_u32`.
#[inline(never)]
fn view_pic_rest(
    vm: &mut Vm,
    cells: *mut u64,
    table: &PicTable,
    atom: Atom,
    id: ObjectId,
) -> Value {
    let (shape_word, word3) = (header_word(cells, id, 0), header_word(cells, id, 3));
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    for entry in &table.entries {
        let shape_aux = entry.shape_aux;
        if shape_aux as u32 != shape {
            if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
                break;
            }
            continue;
        }
        let aux = (shape_aux >> 32) as u32;
        match aux & 0xFF {
            kind if is_own(kind) => {
                let value = own_value(vm, cells, id, word3, entry.slot_or_target & 0x7FFF);
                if !value.is_empty() {
                    return value;
                }
            }
            kind if kind == IcKind::ProtoConst as u32 => {
                let Some(proto) = proto else {
                    return Value::EMPTY;
                };
                return proto_cache::from_prototype(
                    vm,
                    proto,
                    atom,
                    ShapeId(entry.slot_or_target),
                    aux >> 8,
                );
            }
            kind if kind == IcKind::Dictionary as u32 => {
                return view_dictionary(vm, cells, atom, id);
            }
            kind if kind == IcKind::ArrayLength as u32 => {
                if shape == ShapeId::DICT.0 || ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
                    continue;
                }
                let length = match ElementsId::from_raw(header_word(cells, id, 1) as u32) {
                    Some(elements) => vm.heap.elements.len(elements),
                    None => 0,
                };
                return Value::from_u32(length);
            }
            kind if kind == IcKind::TypedLength as u32 => {
                let value = pic_typed_length(vm, cells, aux, atom, id);
                if !value.is_empty() {
                    return value;
                }
            }
            _ => {}
        }
    }
    Value::EMPTY
}

/// Resolves a cached property hit without touching the chunk IC slot.
#[inline(always)]
pub(crate) fn fast_get_other(
    vm: &mut Vm,
    view: RawView,
    cache: &InlineCache,
    slot_aux: u64,
    obj: Value,
) -> Value {
    let kind = (slot_aux as u32) & 0xFF;
    if let Some(id) = obj.as_object() {
        if kind == IcKind::ProtoConst as u32 {
            return view_proto_get(view.cells, vm, cache, slot_aux, id);
        }
        if is_own(kind) {
            return view_own_id(vm, view.cells, cache.shape, slot_aux, id);
        }
        if kind == IcKind::ArrayLength as u32 {
            return view_array_length(view.cells, vm, cache, id);
        }
        if kind == IcKind::Polymorphic as u32 {
            return view_pic_get(view, vm, cache, (slot_aux >> 32) as u32, id);
        }
        return match kind {
            k if k == IcKind::Dictionary as u32 => view_dictionary(vm, view.cells, cache.atom, id),
            k if k == IcKind::Megamorphic as u32 || k == IcKind::TypedLength as u32 => {
                view_elsewhere(vm, view.cells, cache, slot_aux as u32, id)
            }
            _ => Value::EMPTY,
        };
    }
    let (start, member_kind) = if let Some(id) = obj.as_string() {
        if kind == IcKind::StringLength as u32 || kind == IcKind::ArrayLength as u32 {
            return Value::from_u32(vm.heap.strings.len(id));
        }
        let Some(proto) = vm.intrinsics.string_proto else {
            return Value::EMPTY;
        };
        (proto, IcKind::StringMember as u32)
    } else if obj.is_number() {
        let Some(proto) = vm.intrinsics.number_proto else {
            return Value::EMPTY;
        };
        (proto, IcKind::NumberMember as u32)
    } else {
        return Value::EMPTY;
    };
    let inherited = kind == member_kind
        || (kind != IcKind::Uninitialized as u32 && !answered_by_kind(vm, cache.atom));
    if inherited {
        proto_cache::inherited(vm, start, cache.atom)
    } else {
        Value::EMPTY
    }
}

/// What happened when the miss path tried to run a cached accessor in the current loop.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum Entered {
    Entered,
    Done(OpResult),
    Absent,
    Failed(Value),
}

pub(crate) fn pic_accessor_slot(
    vm: &Vm,
    chunk: ChunkId,
    pic_index: u32,
    shape: ShapeId,
) -> Option<u32> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    let table = body.pics.get(pic_index as usize)?;
    let len = table.len();
    table.entries.iter().take(len).find_map(|entry| {
        (entry.shape() == shape && entry.aux() & 0xFF == IcKind::Accessor as u32)
            .then_some(entry.slot_or_target)
    })
}

pub(crate) fn store_accessor_slot(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    shape: ShapeId,
    slot: u32,
) {
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
    else {
        return;
    };
    if cache.aux() == IcKind::Accessor as u32 {
        if let Some(ic) = body.ics.get_mut(ic_index) {
            ic.set_slot_or_pic(slot);
        }
        return;
    }
    if cache.aux() != IcKind::Polymorphic as u32 {
        return;
    }
    let Some(table) = body.pics.get_mut(cache.slot_or_pic() as usize) else {
        return;
    };
    let len = table.len();
    if let Some(entry) = table.entries[..len]
        .iter_mut()
        .find(|entry| entry.shape() == shape && entry.aux() & 0xFF == IcKind::Accessor as u32)
    {
        entry.slot_or_target = slot;
    }
}

/// Whether a polymorphic site holds an accessor entry for `shape`.
#[inline(never)]
fn pic_promises_accessor(vm: &Vm, cache: InlineCache, shape: ShapeId) -> bool {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk) else {
        return false;
    };
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return false;
    };
    let Some(table) = body.pics.get(cache.slot_or_pic() as usize) else {
        return false;
    };
    let len = table.len();
    table.entries.iter().take(len).any(|entry: &PicEntry| {
        entry.shape() == shape && entry.aux() & 0xFF == IcKind::Accessor as u32
    })
}

/// Returns the accessor that `cache` promises for objects like this one. The chunk of the
/// running frame has to own the cache, because that is where its table is.
fn cached_accessor(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Accessor> {
    debug_assert!(may_have_accessor(cache.aux()));
    let kind = cache.aux() & 0xFF;
    let id = object.as_object()?;
    let shape = vm.heap.shape_of(id);
    let expected = if kind == IcKind::Accessor as u32 {
        cache.shape == shape
    } else if kind == IcKind::Megamorphic as u32 {
        cache.aux_meta() != 0
    } else {
        pic_promises_accessor(vm, cache, shape)
    };
    if !expected {
        return None;
    }
    // `caller` and `arguments` of all functions share one function that throws, as getter and as
    // setter. The general path knows the functions for which it has to answer instead.
    proto_cache::accessor(vm, id, cache.atom, kind == IcKind::Megamorphic as u32)
        .filter(|found| found.getter.to_bits() != found.setter.to_bits())
}

pub(crate) fn cached_getter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    cached_accessor(vm, cache, object).map(|accessor| accessor.getter)
}

/// An assignment to the global object can also change a binding outside of it. The general path
/// takes care of that, so it keeps all assignments to that object.
pub(crate) fn cached_setter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    if object.as_object() == vm.global_object {
        return None;
    }
    cached_accessor(vm, cache, object).map(|accessor| accessor.setter)
}

#[inline(always)]
pub(crate) fn element_value_to_index(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
        if (0.0..f64::from(u32::MAX)).contains(&number) && number.fract() == 0.0 {
            return Some(number as u32);
        }
    }
    let _ = (key, vm);
    None
}
